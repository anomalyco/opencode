//! Typed and raw tool construction, schema derivation (`schemars`), stateful [`ToolHandler`], and
//! concurrent tool dispatch.
//!
//! Port of `packages/ai/src/tool.ts` and `packages/ai/src/tool-runtime.ts`.

use std::error::Error as StdError;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

use futures_util::future::try_join_all;
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::error::{AiError, Result};
use crate::schema::events::{StreamEvent, ToolResultEvent};
use crate::schema::messages::ToolCallPart;
use crate::schema::tools::{
    Freeform, ToolDefinition, ToolEntry, ToolNamespace, ToolResultContentPart, ToolResultValue,
};

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Recoverable failure returned from a tool's `execute` handler.
///
/// Returned to the model as a `ToolResultValue::Error` so it can adjust or recover.
#[derive(Debug)]
#[non_exhaustive]
pub struct ToolFailure {
    /// Human-readable message.
    pub message: String,
    /// Cause.
    pub cause: Option<Box<dyn StdError + Send + Sync + 'static>>,
}

impl ToolFailure {
    /// Create a new `ToolFailure`.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            cause: None,
        }
    }

    /// Return a copy with updated cause.
    pub fn with_cause(
        message: impl Into<String>,
        cause: impl StdError + Send + Sync + 'static,
    ) -> Self {
        Self {
            message: message.into(),
            cause: Some(Box::new(cause)),
        }
    }
}

impl fmt::Display for ToolFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for ToolFailure {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.cause
            .as_deref()
            .map(|err| err as &(dyn StdError + 'static))
    }
}

impl From<&str> for ToolFailure {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

impl From<String> for ToolFailure {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

/// Execution context passed to a tool's `execute` handler.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ToolExecuteContext {
    /// Unique identifier.
    pub id: String,
    /// Item or tool name.
    pub name: String,
    /// Optional tool namespace prefix.
    pub namespace: Option<String>,
}

impl ToolExecuteContext {
    /// Create a new `ToolExecuteContext`.
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            namespace: None,
        }
    }

    /// Set the tool namespace prefix.
    pub fn namespace(mut self, namespace: impl Into<String>) -> Self {
        self.namespace = Some(namespace.into());
        self
    }
}

/// Input passed to a typed tool's `to_model_output` projection.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ToolModelOutputInput<I, O> {
    /// Unique identifier.
    pub id: String,
    /// Input payload or arguments.
    pub input: I,
    /// Output payload.
    pub output: O,
}

impl<I, O> ToolModelOutputInput<I, O> {
    /// Create a new `ToolModelOutputInput`.
    pub fn new(id: impl Into<String>, input: I, output: O) -> Self {
        Self {
            id: id.into(),
            input,
            output,
        }
    }
}

/// Stateful tool trait for tools holding shared resources (DB pools, HTTP clients, workspace state)
/// without cloning `Arc`s inside nested closures.
///
/// Convert any `ToolHandler` into a [`Tool`] via [`Tool::from_handler`].
pub trait ToolHandler: Send + Sync + 'static {
    /// Typed JSON input decoded from tool call arguments.
    type Input: DeserializeOwned + JsonSchema + Send + 'static;
    /// Serializable output value returned to the model.
    type Output: Serialize + Send + 'static;

    /// Tool name exposed to the model.
    fn name(&self) -> &str;
    /// Human-readable description guiding when the model should call this tool.
    fn description(&self) -> &str;

    /// Execute one tool invocation with decoded input and call metadata.
    fn execute(
        &self,
        input: Self::Input,
        ctx: ToolExecuteContext,
    ) -> impl Future<Output = std::result::Result<Self::Output, ToolFailure>> + Send;

    /// Optional output JSON Schema advertised on the tool definition.
    fn output_schema(&self) -> Option<Value> {
        None
    }

    /// Whether this tool runs asynchronously (`async: true` on supporting hosts).
    fn is_async(&self) -> Option<bool> {
        None
    }
}

/// Outcome of dispatching a single tool call.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DispatchResult {
    pub result: ToolResultValue,
    pub events: Vec<StreamEvent>,
}

/// A call the loop answers after a step.
///
/// With `error` or `result`, the tool is not executed and the model gets that value back directly.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PendingCall {
    pub call: ToolCallPart,
    pub error: Option<String>,
    pub result: Option<ToolResultValue>,
}

type ToolExecFn = Arc<
    dyn Fn(
            Value,
            ToolExecuteContext,
            Option<RawModelOutputFn>,
        ) -> BoxFuture<'static, Result<ToolResultValue>>
        + Send
        + Sync,
>;

type RawExecFn = Arc<
    dyn Fn(Value, ToolExecuteContext) -> BoxFuture<'static, std::result::Result<Value, ToolFailure>>
        + Send
        + Sync,
>;

type RawModelOutputFn =
    Arc<dyn Fn(&str, &Value, &Value) -> Vec<ToolResultContentPart> + Send + Sync>;

/// Derive a clean JSON Schema object from any `schemars::JsonSchema` type.
///
/// Strips top-level `$schema` and auto-generated `title`, and normalizes empty structs into
/// `{ "type": "object", "properties": {}, "additionalProperties": false }` so providers always
/// receive a valid object parameter schema.
pub(crate) fn json_schema_for<T: JsonSchema>() -> Map<String, Value> {
    let generator = SchemaSettings::draft2020_12().into_generator();
    let root = generator.into_root_schema_for::<T>();
    let mut map = match serde_json::to_value(&root) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    map.remove("$schema");
    map.remove("title");
    if map.get("type").and_then(Value::as_str) == Some("object") && !map.contains_key("properties")
    {
        map.insert("properties".into(), Value::Object(Map::new()));
        map.entry("additionalProperties".to_owned())
            .or_insert(Value::Bool(false));
    }
    map
}

fn validate_freeform(schema: &Value, freeform: &Freeform) -> Result<()> {
    let probe = ToolDefinition::new("", "", schema.clone()).freeform(freeform.clone());
    if probe.freeform_field().is_some() {
        return Ok(());
    }
    let message = match freeform.field_name() {
        None => "A freeform tool needs exactly one parameter, a required string".to_owned(),
        Some(field) => format!("A freeform tool's `{field}` parameter must be a required string"),
    };
    Err(AiError::invalid_request(message))
}

fn project_content(content: Vec<ToolResultContentPart>) -> ToolResultValue {
    if content.len() == 1
        && let ToolResultContentPart::Text { text } = &content[0]
    {
        return ToolResultValue::text(text.clone());
    }
    ToolResultValue::content(content)
}

/// Preserve an already-canonical `ToolResultValue` returned by a legacy raw JSON Schema tool
/// (matching TS `Schema.is(ToolResultValue)`): requires exact known keys (`type` + `value`) and
/// valid typed payload for `content`.
fn try_as_tool_result_value(value: &Value) -> Option<ToolResultValue> {
    let obj = value.as_object()?;
    if obj.len() != 2 || !obj.contains_key("value") {
        return None;
    }
    let tag = obj.get("type")?.as_str()?;
    match tag {
        "json" | "text" | "error" | "content" => serde_json::from_value(value.clone()).ok(),
        _ => None,
    }
}

/// A callable or declaration-only LLM tool bundling its [`ToolDefinition`] and optional async handler.
#[derive(Clone)]
pub struct Tool {
    definition: ToolDefinition,
    executor: Option<ToolExecFn>,
    raw_to_model_output: Option<RawModelOutputFn>,
}

impl fmt::Debug for Tool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tool")
            .field("definition", &self.definition)
            .field("executable", &self.is_executable())
            .finish()
    }
}

impl Tool {
    /// Start building a typed tool deriving its input JSON Schema from `I`.
    ///
    /// Chain [`.execute(...)`](TypedToolBuilder::execute) for an executable tool,
    /// [`.execute_with(...)`](TypedToolBuilder::execute_with) when adding a custom
    /// `to_model_output` projection or runtime output validator, or
    /// [`.build()`](TypedToolBuilder::build) for a declaration-only tool.
    pub fn typed<I>(name: impl Into<String>, description: impl Into<String>) -> TypedToolBuilder<I>
    where
        I: DeserializeOwned + JsonSchema + Send + 'static,
    {
        TypedToolBuilder {
            definition: ToolDefinition::new(
                name,
                description,
                Value::Object(json_schema_for::<I>()),
            ),
            _marker: PhantomData,
        }
    }

    /// Build an executable typed [`Tool`] from a stateful [`ToolHandler`] implementation.
    pub fn from_handler<H: ToolHandler>(handler: H) -> Self {
        let mut definition = ToolDefinition::new(
            handler.name(),
            handler.description(),
            Value::Object(json_schema_for::<H::Input>()),
        );
        definition.output_schema = handler.output_schema();
        definition.is_async = handler.is_async();
        let tool_name = definition.name.clone();
        let handler = Arc::new(handler);
        let executor: ToolExecFn = Arc::new(move |raw_input, ctx, raw_projector| {
            let handler = handler.clone();
            let tool_name = tool_name.clone();
            Box::pin(async move {
                let id = ctx.id.clone();
                let raw_copy = raw_projector.is_some().then(|| raw_input.clone());
                let decoded: H::Input = match serde_json::from_value(raw_input) {
                    Ok(v) => v,
                    Err(err) => {
                        return Ok(ToolResultValue::error(format!("Invalid tool input: {err}")));
                    }
                };
                match handler.execute(decoded, ctx).await {
                    Ok(output) => {
                        let encoded = serde_json::to_value(&output).map_err(|err| {
                            AiError::invalid_output(
                                "tool-runtime",
                                format!(
                                    "Tool {tool_name} returned a value that doesn't match its output schema: {err}"
                                ),
                                None,
                            )
                        })?;
                        if let (Some(project), Some(raw)) = (&raw_projector, &raw_copy) {
                            return Ok(project_content(project(&id, raw, &encoded)));
                        }
                        Ok(ToolResultValue::default_for(encoded))
                    }
                    Err(failure) => Ok(ToolResultValue::error(failure.message)),
                }
            })
        });
        Self {
            definition,
            executor: Some(executor),
            raw_to_model_output: None,
        }
    }

    /// Construct a declaration-only raw JSON Schema tool (for MCP tools or dynamic schemas).
    pub fn raw(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: impl Into<Value>,
    ) -> Self {
        Self {
            definition: ToolDefinition::new(name, description, input_schema),
            executor: None,
            raw_to_model_output: None,
        }
    }

    /// Attach a raw JSON execution handler to a raw tool.
    pub fn execute<F, Fut>(mut self, execute: F) -> Self
    where
        F: Fn(Value, ToolExecuteContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<Value, ToolFailure>> + Send + 'static,
    {
        let handler: RawExecFn = Arc::new(move |input, ctx| Box::pin(execute(input, ctx)));
        self.executor = Some(Arc::new(move |raw_input, ctx, raw_projector| {
            let handler = handler.clone();
            Box::pin(async move {
                let id = ctx.id.clone();
                let raw_copy = raw_projector.is_some().then(|| raw_input.clone());
                match handler(raw_input, ctx).await {
                    Ok(value) => {
                        if let (Some(project), Some(raw)) = (&raw_projector, &raw_copy) {
                            return Ok(project_content(project(&id, raw, &value)));
                        }
                        if let Some(direct) = try_as_tool_result_value(&value) {
                            return Ok(direct);
                        }
                        Ok(ToolResultValue::default_for(value))
                    }
                    Err(failure) => Ok(ToolResultValue::error(failure.message)),
                }
            })
        }));
        self
    }

    /// Attach an output schema to this tool's definition.
    pub fn output_schema(mut self, output_schema: impl Into<Value>) -> Self {
        self.definition.output_schema = Some(output_schema.into());
        self
    }

    /// Attach a custom `to_model_output` projection receiving `(call_id, input, output)` as JSON
    /// values.
    ///
    /// Applies to raw, typed, and [`Tool::from_handler`] tools, replacing any previously attached
    /// projection (including one set via [`TypedToolExecutor::to_model_output`]). `input` is the
    /// raw JSON [`Value`] from the tool call; use [`TypedToolExecutor::to_model_output`] when you
    /// need the decoded `I` with serde defaults applied.
    pub fn to_model_output(
        mut self,
        project: impl Fn(&str, &Value, &Value) -> Vec<ToolResultContentPart> + Send + Sync + 'static,
    ) -> Self {
        self.raw_to_model_output = Some(Arc::new(project));
        self
    }

    /// Configure [`Freeform`] wire encoding, validating that the tool's input schema has a
    /// matching required string parameter.
    pub fn freeform(mut self, freeform: Freeform) -> Result<Self> {
        validate_freeform(&self.definition.input_schema, &freeform)?;
        self.definition.freeform = Some(freeform);
        Ok(self)
    }

    /// Mark this tool as async (`async: true` on supporting OpenAI Responses models).
    pub fn is_async(mut self, is_async: bool) -> Self {
        self.definition.is_async = Some(is_async);
        self
    }

    /// Return name.
    pub fn name(&self) -> &str {
        &self.definition.name
    }

    /// Return description.
    pub fn description(&self) -> &str {
        &self.definition.description
    }

    /// Return definition.
    pub fn definition(&self) -> &ToolDefinition {
        &self.definition
    }

    /// Return whether executable.
    pub fn is_executable(&self) -> bool {
        self.executor.is_some()
    }
}

impl From<Tool> for ToolEntry {
    fn from(tool: Tool) -> Self {
        ToolEntry::Tool(Box::new(tool.definition))
    }
}

impl From<&Tool> for ToolEntry {
    fn from(tool: &Tool) -> Self {
        ToolEntry::Tool(Box::new(tool.definition.clone()))
    }
}

type TypedExecFn<I, O> = Arc<
    dyn Fn(I, ToolExecuteContext) -> BoxFuture<'static, std::result::Result<O, ToolFailure>>
        + Send
        + Sync,
>;
type TypedOutputValidator<O> = Arc<dyn Fn(&O) -> Result<()> + Send + Sync>;
type TypedModelOutputFn<I, O> =
    Arc<dyn Fn(ToolModelOutputInput<I, O>) -> Vec<ToolResultContentPart> + Send + Sync>;

/// Fluent builder returned by [`Tool::typed`].
pub struct TypedToolBuilder<I> {
    definition: ToolDefinition,
    _marker: PhantomData<fn(I)>,
}

impl<I> TypedToolBuilder<I>
where
    I: DeserializeOwned + JsonSchema + Send + 'static,
{
    /// Derive and attach an output JSON Schema from `O`.
    pub fn output_schema<O: JsonSchema>(mut self) -> Self {
        self.definition.output_schema = Some(Value::Object(json_schema_for::<O>()));
        self
    }

    /// Configure [`Freeform`] wire encoding, validating that the input schema has a matching
    /// required string parameter.
    pub fn freeform(mut self, freeform: Freeform) -> Result<Self> {
        validate_freeform(&self.definition.input_schema, &freeform)?;
        self.definition.freeform = Some(freeform);
        Ok(self)
    }

    /// Mark this tool as async (`async: true` on supporting OpenAI Responses models).
    pub fn is_async(mut self, is_async: bool) -> Self {
        self.definition.is_async = Some(is_async);
        self
    }

    /// Attach an async execution handler and return a ready-to-use [`Tool`].
    ///
    /// Invalid JSON arguments from the model become an error `ToolResultValue` so the model can
    /// self-correct. Returning `Err(ToolFailure)` also becomes an error `ToolResultValue`.
    pub fn execute<O, F, Fut>(self, execute: F) -> Tool
    where
        O: Serialize + Send + 'static,
        F: Fn(I, ToolExecuteContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<O, ToolFailure>> + Send + 'static,
    {
        self.execute_with(execute).build()
    }

    /// Attach an async execution handler and return a [`TypedToolExecutor`] so you can chain
    /// [`.output_validator(...)`](TypedToolExecutor::output_validator) or
    /// [`.to_model_output(...)`](TypedToolExecutor::to_model_output) before [`.build()`](TypedToolExecutor::build).
    pub fn execute_with<O, F, Fut>(self, execute: F) -> TypedToolExecutor<I, O>
    where
        O: Serialize + Send + 'static,
        F: Fn(I, ToolExecuteContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<O, ToolFailure>> + Send + 'static,
    {
        TypedToolExecutor {
            definition: self.definition,
            execute: Arc::new(move |input, ctx| Box::pin(execute(input, ctx))),
            output_validator: None,
            to_model_output: None,
        }
    }

    /// Finish building a declaration-only [`Tool`] with no `execute` handler.
    pub fn build(self) -> Tool {
        Tool {
            definition: self.definition,
            executor: None,
            raw_to_model_output: None,
        }
    }
}

impl<I> From<TypedToolBuilder<I>> for Tool
where
    I: DeserializeOwned + JsonSchema + Send + 'static,
{
    fn from(builder: TypedToolBuilder<I>) -> Self {
        builder.build()
    }
}

/// Configurable executable typed tool returned by [`TypedToolBuilder::execute_with`].
pub struct TypedToolExecutor<I, O> {
    definition: ToolDefinition,
    execute: TypedExecFn<I, O>,
    output_validator: Option<TypedOutputValidator<O>>,
    to_model_output: Option<TypedModelOutputFn<I, O>>,
}

impl<I, O> TypedToolExecutor<I, O>
where
    I: DeserializeOwned + JsonSchema + Send + 'static,
    O: Serialize + Send + 'static,
{
    /// Derive and attach an output JSON Schema from `O`.
    pub fn output_schema(mut self) -> Self
    where
        O: JsonSchema,
    {
        self.definition.output_schema = Some(Value::Object(json_schema_for::<O>()));
        self
    }

    /// Attach a runtime output validator that fails with `InvalidOutput` on error.
    pub fn output_validator(
        mut self,
        validator: impl Fn(&O) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.output_validator = Some(Arc::new(validator));
        self
    }

    /// Project the executed tool output into model-visible content parts (requires `I: Clone`).
    pub fn to_model_output(
        mut self,
        project: impl Fn(ToolModelOutputInput<I, O>) -> Vec<ToolResultContentPart>
        + Send
        + Sync
        + 'static,
    ) -> Self
    where
        I: Clone,
    {
        self.to_model_output = Some(Arc::new(project));
        self
    }

    /// Finish building the executable [`Tool`].
    pub fn build(self) -> Tool {
        let tool_name = self.definition.name.clone();
        let execute = self.execute;
        let validator = self.output_validator;
        let projector = self.to_model_output;
        let executor: ToolExecFn = Arc::new(move |raw_input, ctx, raw_projector| {
            let execute = execute.clone();
            let validator = validator.clone();
            let projector = projector.clone();
            let tool_name = tool_name.clone();
            Box::pin(async move {
                let id = ctx.id.clone();
                let mut raw_copy =
                    (projector.is_some() || raw_projector.is_some()).then(|| raw_input.clone());
                let decoded: I = match serde_json::from_value(raw_input) {
                    Ok(v) => v,
                    Err(err) => {
                        return Ok(ToolResultValue::error(format!("Invalid tool input: {err}")));
                    }
                };
                match execute(decoded, ctx).await {
                    Ok(output) => {
                        if let Some(validate) = &validator
                            && let Err(err) = validate(&output)
                        {
                            return Err(AiError::invalid_output(
                                "tool-runtime",
                                format!(
                                    "Tool {tool_name} returned a value that doesn't match its output schema: {}",
                                    err.message()
                                ),
                                None,
                            ));
                        }
                        if raw_projector.is_none()
                            && let (Some(project), Some(raw)) = (&projector, raw_copy.take())
                            && let Ok(input) = serde_json::from_value::<I>(raw)
                        {
                            let content = project(ToolModelOutputInput { id, input, output });
                            return Ok(project_content(content));
                        }
                        let encoded = serde_json::to_value(&output).map_err(|err| {
                            AiError::invalid_output(
                                "tool-runtime",
                                format!(
                                    "Tool {tool_name} returned a value that doesn't match its output schema: {err}"
                                ),
                                None,
                            )
                        })?;
                        if let (Some(project), Some(raw)) = (&raw_projector, &raw_copy) {
                            return Ok(project_content(project(&id, raw, &encoded)));
                        }
                        Ok(ToolResultValue::default_for(encoded))
                    }
                    Err(failure) => Ok(ToolResultValue::error(failure.message)),
                }
            })
        });

        Tool {
            definition: self.definition,
            executor: Some(executor),
            raw_to_model_output: None,
        }
    }
}

impl<I, O> From<TypedToolExecutor<I, O>> for Tool
where
    I: DeserializeOwned + JsonSchema + Send + 'static,
    O: Serialize + Send + 'static,
{
    fn from(exec: TypedToolExecutor<I, O>) -> Self {
        exec.build()
    }
}

/// Conversion into a wire [`ToolEntry`] plus an optional executable [`Tool`] handler, enabling
/// `TextRequest::tools([...])` to accept `Tool`, `&Tool`, `ToolDefinition`, `ToolNamespace`, or `ToolEntry`.
pub trait IntoRequestTool {
    /// Into request tool.
    fn into_request_tool(self) -> (ToolEntry, Option<Tool>);
}

impl IntoRequestTool for Tool {
    fn into_request_tool(self) -> (ToolEntry, Option<Tool>) {
        let entry = ToolEntry::Tool(Box::new(self.definition.clone()));
        (entry, Some(self))
    }
}

impl IntoRequestTool for &Tool {
    fn into_request_tool(self) -> (ToolEntry, Option<Tool>) {
        let entry = ToolEntry::Tool(Box::new(self.definition.clone()));
        (entry, Some(self.clone()))
    }
}

impl IntoRequestTool for ToolDefinition {
    fn into_request_tool(self) -> (ToolEntry, Option<Tool>) {
        (ToolEntry::Tool(Box::new(self)), None)
    }
}

impl IntoRequestTool for ToolNamespace {
    fn into_request_tool(self) -> (ToolEntry, Option<Tool>) {
        (ToolEntry::Namespace(self), None)
    }
}

impl IntoRequestTool for ToolEntry {
    fn into_request_tool(self) -> (ToolEntry, Option<Tool>) {
        (self, None)
    }
}

/// Runtime dispatcher executing canonical [`ToolCallPart`]s against a set of [`Tool`]s.
pub(crate) struct ToolRuntime;

impl ToolRuntime {
    /// Execute one canonical tool call without owning provider IO or continuation.
    ///
    /// Unknown tools, non-executable tools, invalid JSON inputs, and [`ToolFailure`]s become
    /// `ToolResultValue::Error` so the model can self-correct. Output validation errors fail with
    /// [`AiError`] instead.
    pub async fn dispatch(tools: &[Tool], call: &ToolCallPart) -> Result<DispatchResult> {
        let qualified = match &call.namespace {
            Some(ns) => format!("{ns}.{}", call.name),
            None => call.name.clone(),
        };
        let Some(tool) = tools.iter().find(|t| t.name() == qualified) else {
            return Ok(make_dispatch_result(
                call,
                ToolResultValue::error(format!(
                    "No tool named \"{qualified}\" is currently available. Please use a tool from the available tool list."
                )),
            ));
        };
        let Some(executor) = &tool.executor else {
            return Ok(make_dispatch_result(
                call,
                ToolResultValue::error(format!("Tool has no execute handler: {qualified}")),
            ));
        };

        let ctx = ToolExecuteContext {
            id: call.id.clone(),
            name: call.name.clone(),
            namespace: call.namespace.clone(),
        };
        let value = executor(call.input.clone(), ctx, tool.raw_to_model_output.clone()).await?;
        Ok(make_dispatch_result(call, value))
    }

    /// Run a step's pending tool calls concurrently, returning results in call order.
    pub async fn run_tools(tools: &[Tool], calls: &[PendingCall]) -> Result<Vec<DispatchResult>> {
        let futs = calls.iter().map(|item| async move {
            if let Some(err) = &item.error {
                return Ok(make_dispatch_result(
                    &item.call,
                    ToolResultValue::error(err.clone()),
                ));
            }
            if let Some(res) = &item.result {
                return Ok(make_dispatch_result(&item.call, res.clone()));
            }
            Self::dispatch(tools, &item.call).await
        });
        try_join_all(futs).await
    }
}

fn make_dispatch_result(call: &ToolCallPart, value: ToolResultValue) -> DispatchResult {
    DispatchResult {
        result: value.clone(),
        events: vec![StreamEvent::ToolResult(ToolResultEvent {
            id: call.id.clone(),
            name: call.name.clone(),
            namespace: call.namespace.clone(),
            result: value,
            provider_executed: None,
            native: call.native.clone(),
        })],
    }
}

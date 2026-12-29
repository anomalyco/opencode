# opencode-ai

Schema-first multi-provider AI SDK for Rust (Rust port of `@opencode/ai`).  
Supports text generation, streaming, tool loops, prompt caching, WebSocket mode, provider compaction, images, video, speech, transcription, decisions, and embeddings across 38 providers. Extraction is [experimental](#experimental).

## Quick start

Add `opencode-ai` to `Cargo.toml` (lean default features enable only `rustls-ring`, `openai`, `anthropic`, `google`, `openai-compatible`, and `catalog`; opt into `all-providers`, `all-media`, `full`, or individual provider/modality features as needed, or pass `default-features = false` for minimal builds):

```toml
[dependencies]
opencode-ai = "0.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

`opencode_ai::ai` provides top-level async helpers backed by a lazy shared HTTP `Client`, or construct a `Client` directly with `Client::default_http()` / `Client::builder()`. Credentials belong to the provider: without `.api_key(...)`, each provider reads its environment variables (such as `OPENAI_API_KEY`) when a request is sent; `.no_auth()` sends none.

### Text

<!-- quickstart: text -->
```rust
use opencode_ai::providers::openai::OpenAi;
use opencode_ai::{Client, Result, TextRequest};

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    let provider = OpenAi::from_env();
    let model = provider.model("gpt-4.1-mini");

    let answer = client
        .text(TextRequest::prompt(
            model,
            "Name the largest planet in one word.",
        ))
        .await?;
    println!("{answer}");
    Ok(())
}
```

### Full generation

<!-- quickstart: generate -->
```rust
use opencode_ai::providers::openai::OpenAi;
use opencode_ai::{Client, Result, TextRequest};

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    let provider = OpenAi::from_env();

    let response = client
        .generate(
            TextRequest::prompt(
                provider.model("gpt-4.1-mini"),
                "Say hello in one short sentence.",
            )
            .system("You are concise.")
            .max_tokens(40)
            .temperature(0.0),
        )
        .await?;

    let text = response.message.text(); // also response.message.reasoning() and response.message.tool_calls()
    let tokens = response.usage.as_ref().and_then(|u| u.total_tokens);
    let reason = response.finish.reason; // Stop, Length, ToolCalls, ContentFilter, Error or Unknown
    println!("{text} ({tokens:?} tokens, {reason:?})");
    Ok(())
}
```

### Streaming & collecting

<!-- quickstart: stream -->
```rust
use opencode_ai::providers::openai::OpenAi;
use opencode_ai::{Client, Result, StreamEvent, TextRequest};

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    let provider = OpenAi::from_env();

    // A TextRequest is plain, provider-neutral data you can keep, clone, edit and send again.
    let request = TextRequest::prompt(provider.model("gpt-4.1-mini"), "Count from 1 to 5.")
        .temperature(0.0);

    let mut text = String::new();
    let mut stream = client.stream(request).await?;
    while let Some(event) = stream.next().await {
        match event? {
            StreamEvent::TextDelta(d) => text.push_str(&d.text),
            StreamEvent::Finish(f) => {
                let _ = (
                    f.finish.reason,
                    f.usage.as_ref().and_then(|u| u.total_tokens),
                );
            }
            _ => {}
        }
    }
    println!("{text}");
    Ok(())
}
```

Or fold the stream directly into a `TextResponse` with `collect_response`:

<!-- quickstart: collect -->
```rust
use opencode_ai::providers::openai::OpenAi;
use opencode_ai::{Client, Result, TextRequest};

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    let request = TextRequest::prompt(
        OpenAi::from_env().model("gpt-4.1-mini"),
        "Count from 1 to 5.",
    )
    .temperature(0.0);

    // `collect_response` folds the events of `stream` into one `TextResponse` instead.
    let result = client.stream(request).await?.collect_response().await?;
    println!("{}", result.message.text());
    Ok(())
}
```

### Multi-turn conversations & canonical messages

<!-- quickstart: conversation -->
```rust
use opencode_ai::providers::openai::OpenAi;
use opencode_ai::{Client, Message, Result, TextRequest};

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    let model = OpenAi::from_env().model("gpt-4.1-mini");

    let first = TextRequest::messages(
        model,
        [Message::user("My favorite color is teal. Remember it.")],
    )
    .system("Answer in one word.")
    .temperature(0.0);
    let reply = client.generate(first.clone()).await?;

    // A request is plain data: clone it to append the reply and the next turn.
    let mut second = first;
    second.messages.push(Message::assistant(reply.message));
    second
        .messages
        .push(Message::user("What is my favorite color?"));
    let answer = client.generate(second).await?.message.text();
    println!("{answer}");
    Ok(())
}
```

Build structured canonical messages with typed parts (add `serde_json = "1"` to `Cargo.toml`):

<!-- quickstart: messages -->
```rust
use opencode_ai::providers::openai::OpenAi;
use opencode_ai::schema::options::CacheMessagesPolicy;
use opencode_ai::{
    AssistantContentPart, CacheHint, CachePolicy, CachePolicyObject, CompactionPart, Message,
    ReasoningEffort, ReasoningPart, SystemPart, TextPart, TextRequest, ToolCallPart,
    ToolDefinition, ToolResultPart, ToolResultValue, UserContentPart,
};
use serde_json::json;

fn main() {
    let call = ToolCallPart::new("call_1", "weather", json!({ "city": "Paris" }));
    let messages =
        vec![
            Message::user_parts([UserContentPart::Text(TextPart::new(
                "What's the weather in Paris?",
            ))]),
            Message::assistant_parts([
                AssistantContentPart::Reasoning(ReasoningPart::new(
                    "I should call the weather tool.",
                )),
                AssistantContentPart::ToolCall(call.clone()),
            ]),
            Message::tool(ToolResultPart::new(
                &call.id,
                &call.name,
                ToolResultValue::json(json!({ "celsius": 18 })),
            )),
            // An operator instruction at this point in the conversation, distinct from `system`.
            Message::system("Answer in French from now on."),
            Message::effort(Some(ReasoningEffort::Low), None),
            Message::assistant_parts([AssistantContentPart::Compaction(
                CompactionPart::summary("anthropic", None, Some("Summary so far...".into())),
            )]),
        ];

    let request = TextRequest::messages(OpenAi::from_env().model("gpt-5.4-mini"), messages)
        .system_parts([SystemPart::new("You are concise.").cache(CacheHint::ephemeral())])
        .tool(ToolDefinition::new(
            "weather",
            "Get the weather.",
            json!({ "type": "object" }),
        ))
        .cache(CachePolicy::Custom(CachePolicyObject {
            tools: Some(false),
            messages: Some(CacheMessagesPolicy::Tail(2)),
            ttl: Some(std::time::Duration::from_secs(3600)),
            ..Default::default()
        }));
    println!(
        "{} ({} messages)",
        request.model.id(),
        request.messages.len()
    );
}
```

The topic sections below show focused excerpts (assuming `client` and `provider` from above); complete runnable examples live in `crates/opencode-ai/examples/`.

## Custom client, middleware & timeouts

`Client::builder()` builds a client with its own `Transport`, client-wide `HttpMiddleware`, or WebSocket pool. Every call verb returns an `IntoFuture` call builder, so per-call `.middleware(...)`, `.websocket(...)`, or `.poll(...)` chains directly before `.await`.

<!-- example: http_middleware#client -->
```rust
// Client-wide middleware runs on every request the client makes, outside per-call middleware.
let mut builder = Client::builder().middleware(middleware_fn(|mut req, next| async move {
    req.set_header("x-team", "search");
    next.run(req).await
}));
if let Some(transport) = transport {
    builder = builder.transport(transport);
}
let client = builder.build()?;
```

<!-- example: http_middleware#per-call -->
```rust
// Per-call middleware runs inside the client's, on every request the call makes.
let statuses = Arc::new(Mutex::new(Vec::new()));
let statuses_hook = Arc::clone(&statuses);
let answer = client
    .text(TextRequest::prompt(model, "Say ok."))
    .middleware(middleware_fn(move |req, next| {
        let statuses = Arc::clone(&statuses_hook);
        async move {
            let response = next.run(req).await?;
            statuses.lock().unwrap().push(response.status);
            Ok(response)
        }
    }))
    .await?;
```

Per-phase timeouts default to `headers = 300s`, `chunk = 900s`, and unbounded `total`. Override them on a `ModelDefinition` or per `TextRequest`:

<!-- example: http_timeouts#timeouts -->
```rust
// A model default: no more than 10 seconds to the response headers.
let model = provider.model_with(
    "gpt-4.1-mini",
    ModelDefinition::default().http(HttpOptions::default().timeout(TimeoutConfig {
        headers: Some(Timeout::Duration(Duration::from_secs(10))),
        ..Default::default()
    })),
)?;

// A request's own limit: the whole call, or per phase. `Timeout::Disabled` turns a limit off.
let quick =
    client
        .text(TextRequest::prompt(model.clone(), "Say one.").http(
            HttpOptions::default().timeout(TimeoutConfig::total(Duration::from_secs(30))),
        ))
        .await?;
let phased = client
    .text(
        TextRequest::prompt(model, "Say two.").http(HttpOptions::default().timeout(
            TimeoutConfig {
                total: Some(Timeout::Duration(Duration::from_secs(60))),
                headers: Some(Timeout::Duration(Duration::from_secs(15))),
                chunk: Some(Timeout::Duration(Duration::from_secs(5))),
            },
        )),
    )
    .await?;
```

## Tools

### Tool loop & `collect`

`stream` runs one model call; `agent_loop` runs executable tools concurrently and calls the model again until it stops calling tools or `.until(...)` returns `true`. Call `.collect().await` on the loop builder to fold every step into one `Collected` result. Tools are sent in the exact order given so prompt caches stay reusable.

<!-- example: tools_loop#loop -->
```rust
let weather = Tool::typed::<WeatherInput>("weather", "Get the current temperature for a city.")
    .output_schema::<WeatherOutput>()
    .execute(|input, _ctx| async move {
        Ok(WeatherOutput {
            celsius: if input.city == "Paris" { 18 } else { 25 },
        })
    });

let mut events = client
    .agent_loop(
        TextRequest::prompt(
            model.clone(),
            "Is it warmer in Paris or in Lisbon right now?",
        )
        .tools([weather.clone()]),
    )
    .until(|state| state.steps.len() >= 4)
    .await?;
while let Some(event) = events.next().await {
    match event? {
        StreamEvent::ToolResult(ev) => println!("{} {:?}", ev.name, ev.result),
        StreamEvent::StepFinish(ev) => println!("step {:?}", ev.finish.reason),
        _ => {}
    }
}
```

<!-- example: tools_loop#loop-collect -->
```rust
let result = client
    .agent_loop(TextRequest::prompt(model, "How warm is Paris?").tools([weather]))
    .collect()
    .await?;
let _history = &result.messages; // each step's assistant message and tool results
```

### Typed & raw JSON Schema tools

`Tool::typed::<I>(name, desc)` returns one unified builder (with optional `.output_schema::<O>()`, `.execute(...)`, `.execute_with(...)`, or `.build()`) that derives JSON Schema from any `serde::Deserialize + schemars::JsonSchema` type. `Tool::raw` accepts a `serde_json::Value` JSON Schema (such as an MCP tool's) and hands arguments to your handler as `serde_json::Value`; stateful tools can also implement `ToolHandler` via `Tool::from_handler`:

<!-- example: tools_schemas#schemas -->
```rust
// Typed tools derive their JSON Schema automatically via `schemars::JsonSchema`.
let convert = Tool::typed::<ConvertInput>("convert", "Convert an amount between currencies.")
    .execute(|input, _ctx| async move {
        let converted = input.amount * 0.9;
        Ok(if converted.fract() == 0.0 {
            json!(converted as i64)
        } else {
            json!(converted)
        })
    });
let rate = Tool::typed::<RateInput>("rate", "Get an exchange rate.")
    .execute(|_input, _ctx| async move { Ok(0.9_f64) });
// A raw JSON Schema, such as an MCP tool's: arguments arrive as `serde_json::Value`.
let holidays = Tool::raw(
    "holidays",
    "List public holidays for a country.",
    json!({
        "type": "object",
        "properties": { "country": { "type": "string" } },
        "required": ["country"]
    }),
)
.execute(|_input, _ctx| async move { Ok(json!(["2026-12-25"])) });

let answer = client
    .agent_loop(
        TextRequest::prompt(model, "Convert 100 USD to EUR.").tools([convert, rate, holidays]),
    )
    .collect()
    .await?;
```

### Manual tool calls

A tool built with `Tool::typed::<T>(name, desc).build()` has no `execute` handler: the SDK declares it to the model and you handle tool calls yourself.

<!-- example: tools_tool_calls#tool-calls -->
```rust
// A tool without `execute` is only described to the model; you run its calls yourself.
let lookup =
    Tool::typed::<OrderLookup>("lookup_order", "Look up an order's status by ID.").build();
let mut messages = vec![Message::user("Where is order A-17?")];

// Force the tool on the first call.
let first = client
    .generate(
        TextRequest::messages(model.clone(), messages.clone())
            .tools([lookup.clone()])
            .tool_choice(ToolChoice::tool("lookup_order")),
    )
    .await?;

messages.push(Message::assistant(first.message.clone()));
for call in first.message.tool_calls() {
    messages.push(Message::tool(ToolResultPart::new(
        &call.id,
        &call.name,
        ToolResultValue::json(json!({ "status": "shipped" })),
    )));
}

let second = client
    .generate(TextRequest::messages(model, messages).tools([lookup]))
    .await?;
let answer = second.message.text();
```

### Freeform tools

A single-property tool whose sole field is a required string (or a tool with additional properties that names its required string parameter via `.field("...")`) can set `.freeform(...)` (`Freeform::text()`, `Freeform::regex(...)`, or `Freeform::lark(...)`) so OpenAI models emit raw text matching the grammar while calls and history stay normalized to JSON objects:

<!-- example: tools_freeform#freeform -->
```rust
// The model writes `expression` as raw text matching the grammar instead of JSON arguments.
let calculate = Tool::typed::<ExpressionInput>(
    "calculate",
    "Evaluate an arithmetic expression such as 12*7.",
)
.freeform(Freeform::regex("^[0-9+*/() -]+$"))?
.build();

let response = client
    .generate(
        TextRequest::prompt(model, "What is 12 times 7? Use the calculator.")
            .tools([calculate])
            .tool_choice(ToolChoice::required())
            .reasoning(opencode_ai::ReasoningEffort::Low),
    )
    .await?;
let inputs: Vec<Value> = response
    .message
    .tool_calls()
    .into_iter()
    .map(|call| call.input.clone())
    .collect(); // input is always the { expression } object
```

### Async tools

Tools marked `.is_async(true)` can reply with `.running(true)` while the model continues working, then deliver the final result later under the same call ID:

<!-- example: tools_async_tools#async-tools -->
```rust
// Models with `capabilities.tools.async` take async tools: a call can answer later while the model keeps working.
let weather = Tool::typed::<WeatherInput>(
    "get_weather",
    "Look up the weather for a city. Slow: the result arrives later.",
)
.is_async(true)
.build();
let system =
    "Start the weather lookup, then answer the rest without waiting. Never invent the weather.";
let build_req = |messages: Vec<Message>| {
    TextRequest::messages(model.clone(), messages)
        .system(system)
        .tools([weather.clone()])
        .reasoning(opencode_ai::ReasoningEffort::Low)
};

let mut messages = vec![Message::user(
    "Check the weather for Paris. Meanwhile, name one museum there.",
)];
let first = client.generate(build_req(messages.clone())).await?;
let call = first.message.tool_calls()[0].clone();

// Answer that the call is still running; the model keeps working.
messages.push(Message::assistant(first.message));
messages.push(Message::tool(
    ToolResultPart::new(&call.id, &call.name, ToolResultValue::text("Started.")).running(true),
));
let second = client.generate(build_req(messages.clone())).await?;

// The final result goes out later under the same call ID.
messages.push(Message::assistant(second.message));
messages.push(Message::tool(ToolResultPart::new(
    &call.id,
    &call.name,
    ToolResultValue::text("22°C and clear"),
)));
let answer = client.generate(build_req(messages)).await?.message.text();
```

## Outcomes & errors

- `generate`, `stream`, and `agent_loop` report how the model stopped as data in `FinishDetails`.
- `text` returns a `String` only for `FinishReason::Stop`; any other stop fails with `AiErrorReason::Incomplete`, carrying `finish` and `error.partial()`.

<!-- example: basics_outcomes#outcomes -->
```rust
// `generate`, `stream` and `agent_loop` report how the model stopped as data.
// This answer runs out of tokens.
let response = client
    .generate(
        TextRequest::prompt(
            provider.model("gpt-4.1-mini"),
            "Write a long poem about the sea.",
        )
        .max_tokens(16),
    )
    .await?;
if response.finish.reason == FinishReason::Length {
    println!(
        "cut off after {:?} tokens",
        response.usage.as_ref().and_then(|u| u.output_tokens)
    );
}
```

<!-- example: errors_incomplete#incomplete -->
```rust
// `text` returns only complete answers. Any other finish fails with `AiErrorReason::Incomplete`,
// whose `finish` says why, and `error.partial()` holds what arrived.
let partial = match client
    .text(
        TextRequest::prompt(
            provider.model("gpt-4.1-mini"),
            "Write a long poem about the sea.",
        )
        .max_tokens(16),
    )
    .await
{
    Ok(text) => Some(text),
    Err(err) => match err.reason() {
        AiErrorReason::Incomplete { finish, .. } if finish.reason == FinishReason::Length => {
            err.partial().map(|p| p.text.clone())
        }
        _ => return Err(err),
    },
};
```

Every failure is a single `AiError` wrapping a 17-variant `AiErrorReason` enum (`RateLimit`, `QuotaExceeded`, `ContextOverflow`, `PayloadTooLarge`, `MediaLimit`, `InvalidReasoning`, `InvalidRequest`, `Authentication`, `ContentFilter`, `Provider`, `InvalidOutput`, `Timeout`, `Network`, `Unsupported`, `ProviderConfiguration`, `Incomplete`, `JobIncomplete`).

<!-- example: errors_reasons#reasons -->
```rust
// Every failure is an `AiError`; shared diagnostics live once on `err` while `err.reason()` is minimal.
let describe = |err: &AiError| match err.reason() {
    AiErrorReason::RateLimit { retry_after, .. } => {
        format!(
            "retry in {:?}",
            retry_after.unwrap_or(std::time::Duration::from_secs(1))
        )
    }
    AiErrorReason::InvalidRequest { .. } => {
        format!("rejected: {:?} {:?}", err.status(), err.code()) // e.g. Some(404) Some("model_not_found")
    }
    AiErrorReason::Authentication => {
        format!("bad credentials: {:?}", err.status()) // .status(), .code(), .retry_after(), .http(), .body()
    }
    other => format!("{other:?}"),
};

let unknown_model = match client
    .text(TextRequest::prompt(
        provider.model("gpt-does-not-exist"),
        "Hi",
    ))
    .await
{
    Ok(text) => text,
    Err(err) => describe(&err),
};
let bad_key = match client
    .text(TextRequest::prompt(
        openai::OpenAi::from_env()
            .api_key("sk-invalid")
            .model("gpt-4.1-mini"),
        "Hi",
    ))
    .await
{
    Ok(text) => (text, false, false),
    Err(err) => (
        describe(&err),
        err.is_retryable(),
        err.is_context_overflow(),
    ),
};
```

<!-- example: errors_retry#retry -->
```rust
// Retry what the provider says may succeed when sent again, after the delay it asked for.
let answer = with_retries(3, || {
    client.text(TextRequest::prompt(
        provider.model("gpt-4.1-mini"),
        "Say ok.",
    ))
})
.await?;
```

## Raw provider events

Set `.include_raw(true)` on a `TextRequest` to receive every provider JSON frame as `StreamEvent::Raw` before the normalized events parsed from it:

<!-- example: basics_raw_events#raw-events -->
```rust
// `include_raw(true)` adds every provider frame as a `StreamEvent::Raw`,
// before the events parsed from it.
let mut frames: Vec<Value> = Vec::new();
let mut stream = client
    .stream(TextRequest::prompt(provider.model("gpt-4.1-mini"), "Say hi.").include_raw(true))
    .await?;
while let Some(event) = stream.next().await {
    if let StreamEvent::Raw(raw) = event? {
        frames.push(raw.data);
    }
}
```

## Media assets & inputs

`MediaAsset` is the single asset type shared across multimodal messages, tool results, images, video, speech, transcription, decisions, and embeddings. Build assets with `MediaAsset::{from_bytes, from_base64, from_url, from_provider_ref, from_data_url, from_file, from_file_sync}` (or `ai::media().file` / `client.media().file`), and read, stream, or persist them lazily via `MediaAsset::{bytes, base64, data_url, chunks, materialize, write}` or `client.media()` / `ai::media()`.

<!-- example: media_inputs#assets -->
```rust
// One asset type for messages, tool results and media requests.
// Sniffed from magic bytes, else from the extension.
let photo = MediaAsset::from_file(photo_path).await?;
let bytes = photo.bytes(client).await?;

let _same = [
    MediaAsset::from_bytes(bytes, "image/jpeg"),
    MediaAsset::from_base64(photo.base64(client).await?, "image/jpeg"),
    MediaAsset::from_data_url(&photo.data_url(client).await?)?,
];
// Downloads lazily on read; provider refs forward only to the matching provider.
let _remote = MediaAsset::from_url("https://example.com/receipt.png").media_type("image/png");
let _stored = MediaAsset::from_provider_ref("openai", "file_123").media_type("application/pdf");

let mut streamed = 0usize;
let mut chunks = photo.chunks(client).await?;
while let Some(chunk) = chunks.next().await {
    streamed += chunk?.len();
}
let owned = photo.materialize(client).await?;
owned.write(client, copy_path).await?;
```

<!-- example: media_inputs#media-prompt -->
```rust
// Message media parts take a `MediaAsset` directly.
let description = client
    .text(TextRequest::prompt_parts(
        provider.model("gpt-4.1-mini"),
        [
            UserContentPart::Text(TextPart::new("Describe this image in five words.")),
            UserContentPart::Media(MediaPart::new(photo)),
        ],
    ))
    .await?;
```

## Image generation

`client.image()` (and `ai::image()`) supports inline generation and editing, streaming partial previews (`stream`), and queued jobs (`start`, `status`, `result`, `cancel`).

<!-- example: media_image#image -->
```rust
let response = client
    .image()
    .generate(
        ImageRequest::new(
            provider.image("gpt-image-2"),
            "A small red lighthouse on a rock, flat illustration",
        )
        .aspect("1:1")
        .resolution("1K")
        .native(
            OpenAiImageOptions::default()
                .quality("low")
                .output_format("jpeg")
                .output_compression(30),
        ),
    )
    .await?;
let image = &response.images[0]; // a MediaAsset with owned bytes or a provider URL
let bytes = client.media().bytes(image).await?; // also client.media().write, base64, data_url, chunks (or image.write(client, ...))
```

### Partial image previews

<!-- example: media_image_stream#image-stream -->
```rust
// OpenAI's GPT image models stream previews before the final image.
let mut kinds = Vec::new();
let mut stream = client
    .image()
    .stream(
        ImageRequest::new(
            provider.image("gpt-image-2"),
            "A paper boat on a pond, flat illustration",
        )
        .native(
            OpenAiImageOptions::default()
                .quality("low")
                .partial_images(1)
                .output_format("jpeg")
                .output_compression(30),
        ),
    )
    .await?;
while let Some(event) = stream.next().await {
    kinds.push(event?.event_type()); // "image-partial", then "image", then "finish"
}
```

### Queued image jobs & Google Interactions images

<!-- example: media_image_jobs#image-jobs -->
```rust
// Queued image routes (such as Google Interactions images) take the same job calls as video.
// Inline and streamed image routes fail with an `Unsupported` reason before sending anything.
let model = provider.image("gpt-image-2");
let outcome = match client
    .image()
    .start(ImageRequest::new(model.clone(), "A lighthouse"))
    .await
{
    Ok(job) => {
        let status = client.image().status(&model, &job.id).await?;
        if status.is_completed() {
            let _ = client.image().result(&model, &job.id).await?;
        } else {
            client.image().cancel(&model, &job.id).await?;
        }
        status.label().to_owned()
    }
    Err(err) => match err.reason() {
        AiErrorReason::Unsupported { operation, .. } => operation.clone(),
        _ => return Err(err),
    },
};
```

Google Interactions images (`provider.interactions_image(id)`, API name `"interactions-images"`) runs in background mode (`background: true`, `store: true`) by default and supports all four job operations (`start`, `status`, `result`, `cancel`); `generate` and `stream` poll automatically:

<!-- example: media_google_interactions_image#google-interactions-image -->
```rust
let model = provider.interactions_image("gemini-nano-banana-3");

// Runs in background mode and polls automatically, so long 4K/8K or multi-layer generations
// never hit HTTP header timeouts.
let poll = PollConfig::new()
    .interval(Duration::from_secs(5))
    .timeout(Duration::from_secs(10 * 60));
let first = client
    .image()
    .generate(
        ImageRequest::new(
            model.clone(),
            "A simple flat blue lighthouse centered on a plain white background.",
        )
        .aspect("1:1")
        .resolution("1K")
        .native(GoogleInteractionsImageOptions {
            response_format: Some(json!({ "mime_type": "image/jpeg" })),
            generation_config: Some(json!({ "thinking_level": "minimal" })),
            ..Default::default()
        }),
    )
    .poll(poll)
    .await?;

let interaction_id = first
    .native
    .as_ref()
    .and_then(|m| m.get("google"))
    .and_then(|g| g.get("interactionId"))
    .and_then(|v| v.as_str())
    .unwrap_or_default()
    .to_owned();

// Chain a stateful follow-up edit without re-uploading the generated image.
let edited = client
    .image()
    .generate(
        ImageRequest::new(model, "Add a bright yellow sun in the top right corner.")
            .aspect("1:1")
            .resolution("1K")
            .native(GoogleInteractionsImageOptions {
                previous_interaction_id: Some(interaction_id),
                response_format: Some(json!({ "mime_type": "image/jpeg" })),
                generation_config: Some(json!({ "thinking_level": "minimal" })),
                ..Default::default()
            }),
    )
    .poll(poll)
    .await?;
let bytes = client.media().bytes(&edited.images[0]).await?;
```

## Video generation

Video generation runs as a job: `generate` and `stream` poll until completion, while `start`, `status`, `result`, and `cancel` let you persist the provider job ID across restarts.

<!-- example: media_video#video -->
```rust
let model = provider.video("grok-imagine-video-1.5");

// Submits the job, polls it every 5 seconds and returns the videos.
let response = client
    .video()
    .generate(
        VideoRequest::new(
            model,
            "A single red balloon drifting slowly upward against a clear blue sky.",
        )
        .aspect("16:9")
        .resolution("480p")
        .duration(Duration::from_secs(2)),
    )
    .poll(
        PollConfig::new()
            .interval(Duration::from_secs(5))
            .timeout(Duration::from_secs(10 * 60)),
    )
    .await?;
// Finished videos are usually URLs that expire: download them with write, chunks or materialize.
let video = client.media().materialize(&response.videos[0]).await?;
```

<!-- example: media_video_jobs#video-jobs -->
```rust
let model = provider.video("grok-imagine-video-1.5");
let job = client
    .video()
    .start(
        VideoRequest::new(
            model.clone(),
            "A single red balloon drifting slowly upward against a clear blue sky.",
        )
        .aspect("16:9")
        .resolution("480p")
        .duration(Duration::from_secs(2)),
    )
    .await?;
// Store job.id with the provider and model ID; reading it back after a restart is the same call.

let status = client.video().status(&model, &job.id).await?;
if !status.is_completed() {
    // xAI cancels via DELETE /videos/{id}; providers without a cancel endpoint fail with Unsupported.
    if let Err(err) = client.video().cancel(&model, &job.id).await
        && !matches!(err.reason(), AiErrorReason::Unsupported { .. })
    {
        return Err(err);
    }
    return Ok(0);
}
let response = client.video().result(&model, &job.id).await?;
let bytes = client.media().bytes(&response.videos[0]).await?;
```

## Speech generation

`client.speech()` (and `ai::speech()`) supports both full-clip `generate` and incremental `stream` across OpenAI, Google Gemini TTS, ElevenLabs, Cartesia, and Deepgram:

<!-- example: media_speech#speech -->
```rust
// The whole file.
let response = client
    .speech()
    .generate(
        SpeechRequest::new(model.clone(), "Hello from OpenCode.")
            .voice("coral")
            .format("mp3")
            .instructions("Warm and unhurried."),
    )
    .await?;
let _audio = &response.audio; // a MediaAsset; save it with client.media().write(&response.audio, "hello.mp3").await?

// Chunks as they arrive, then one finish with the assembled clip.
let mut received = 0usize;
let mut stream = client
    .speech()
    .stream(
        SpeechRequest::new(model, "Hello from OpenCode.")
            .voice("coral")
            .format("pcm"),
    )
    .await?;
while let Some(event) = stream.next().await {
    if let SpeechEvent::AudioDelta { chunk } = event? {
        received += chunk.len();
    }
}
```

## Transcription

`client.transcription()` (and `ai::transcription()`) supports inline, streaming, and queued routes across OpenAI, Google, Deepgram, ElevenLabs, and AssemblyAI:

<!-- example: media_transcription#transcription -->
```rust
let model = provider.transcription("gpt-4o-mini-transcribe");
let audio = client.media().file(audio_path).await?;

let response = client
    .transcription()
    .generate(TranscriptionRequest::new(model.clone(), audio.clone()).language("en"))
    .await?;

// Text deltas as the model transcribes, then one finish with the whole transcript.
let mut streamed = String::new();
let mut stream = client
    .transcription()
    .stream(TranscriptionRequest::new(model, audio).language("en"))
    .await?;
while let Some(event) = stream.next().await {
    if let TranscriptionEvent::TextDelta { text } = event? {
        streamed.push_str(&text);
    }
}
```

<!-- example: media_transcription_jobs#transcription-jobs -->
```rust
// AssemblyAI is queued: `generate` and `stream` poll it for you, or manage the job yourself.
let model = provider.transcription("universal-3-5-pro");
let audio = client.media().file(audio_path).await?;

let job = client
    .transcription()
    .start(TranscriptionRequest::new(model.clone(), audio).diarize(true))
    .await?; // uploads the audio, then submits
let status = client.transcription().status(&model, &job.id).await?;
if !status.is_completed() {
    // AssemblyAI has no cancel endpoint, so `cancel` fails with an Unsupported reason.
    if let Err(err) = client.transcription().cancel(&model, &job.id).await
        && !matches!(err.reason(), AiErrorReason::Unsupported { .. })
    {
        return Err(err);
    }
    return Ok(match status {
        JobStatus::Running(_) => "running".into(),
        JobStatus::Completed => "completed".into(),
        JobStatus::Failed { .. } => "failed".into(),
        JobStatus::Cancelled => "cancelled".into(),
        JobStatus::Expired => "expired".into(),
        _ => "unknown".into(),
    });
}
let transcript = client.transcription().result(&model, &job.id).await?;
let _segments = &transcript.segments; // [{ text, startSeconds, endSeconds, speaker: "A" }]
```

## Decisions

Decision models answer typed `predicate`, `choice`, and `score` questions over text, JSON, and media parts:

<!-- example: media_decisions#decisions -->
```rust
use opencode_ai::providers::openai;

let photo = MediaAsset::from_file(photo_path).await?;
let response = client
    .decide(DecisionRequest::new(
        provider.decision("gpt-6-luna"),
        [
            DecisionPart::text(
                "I was charged twice for this order. Please refund the duplicate payment.",
            ),
            DecisionPart::media(photo),
        ],
        [
            DecisionQuestion::predicate("refund", "Is the customer asking for a refund?"),
            DecisionQuestion::choice(
                "department",
                "Which team should handle this?",
                [
                    ChoiceOption::with_description("billing", "Payments and refunds"),
                    ChoiceOption::new("technical"),
                ],
            ),
            DecisionQuestion::score(
                "urgency",
                "How urgent is this?",
                [
                    ScoreLevel::new("Can wait"),
                    ScoreLevel::new("Needs prompt attention"),
                    ScoreLevel::new("Blocking revenue"),
                ],
            ),
        ],
    ))
    .await?;
```

## Embeddings

Embedding models turn text or media values into vectors in input order:

<!-- example: media_embeddings#embeddings -->
```rust
use opencode_ai::providers::openai;

let response = client
    .embed(
        EmbeddingRequest::new(
            provider.embedding("text-embedding-3-small"),
            ["I was charged twice.", "How do I reset my password?"],
        )
        .dimensions(256)
        .input_type(EmbeddingInputType::Document),
    )
    .await?;
let [charge, password] = response.embeddings.as_slice() else {
    unreachable!("two inputs produce two embeddings");
};
```

## WebSocket mode

Enable the `websocket` Cargo feature to stream OpenAI Responses over a persistent `WebSocketPool` with session reuse, automatic rotation, idle closing, and HTTP/SSE fallback:

<!-- example: websocket_pool#pool -->
```rust
// OpenAI Responses can stream over a WebSocket. A pool keeps one socket per session, so each call after the first
// sends only the new input.
let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
let events_cb = events.clone();
let mut settings = WebSocketPoolSettings::new()
    .close_idle_after(Duration::from_secs(10 * 60))
    .fallback(WebSocketFallback::Never) // fail instead of falling back to HTTP
    .on_event(move |event| {
        events_cb
            .lock()
            .expect("events lock")
            .push(event.event_type.as_str().to_owned());
    });
if let Some(c) = connector {
    settings = settings.connector(c);
}
let pool = WebSocketPool::new(settings)?;
let client = Client::builder().websocket_pool_arc(pool.clone()).build()?;

let model = provider.model("gpt-4.1-mini");
let mut messages = vec![Message::user("Remember the number 7. Reply with ok.")];
let first = client
    .generate(TextRequest::messages(model.clone(), messages.clone()))
    .websocket(WebSocketOptions::session("chat-123"))
    .await?;
messages.push(Message::assistant(first.message));
messages.push(Message::user("Which number did I ask you to remember?"));
let second = client
    .generate(TextRequest::messages(model, messages))
    .websocket(WebSocketOptions::session("chat-123").idle_timeout(Duration::from_secs(60)))
    .await?;

pool.close("chat-123").await; // or pool.close_all().await
```

## Provider compaction

Check support with `client.can_compact(&request, mechanism)` (or `ai::can_compact`). OpenAI, Azure, and xAI Responses support explicit endpoint compaction (`POST /responses/compact`); OpenAI Responses also supports streamed checkpoint compaction (`compaction_trigger`):

### Explicit compaction

<!-- example: compaction_endpoint#endpoint -->
```rust
let request = TextRequest::messages(
    provider.model("gpt-5.4-mini"),
    [
        Message::user("My name is Ada and I am planning a trip to Lisbon in May."),
        Message::assistant_text("Great choice! Lisbon in May is warm and sunny."),
        Message::user("I like seafood and old trams."),
    ],
)
.reasoning(opencode_ai::ReasoningEffort::Low);

// One call to /responses/compact. `replacement` replaces the whole input window; don't append it.
assert!(client.can_compact(&request, CompactionMechanism::Endpoint));
let compacted = client.compact(request.clone()).await?;
let mut next_messages = compacted.replacement.clone();
next_messages.push(Message::user("What is my name?"));
let mut next = request;
next.messages = next_messages;
let answer = client.generate(next).await?.message.text();
```

### Streamed checkpoint compaction

<!-- example: compaction_checkpoint#checkpoint -->
```rust
let messages = vec![
    Message::user("My name is Ada and I am planning a trip to Lisbon in May."),
    Message::assistant_text("Great choice! Lisbon in May is warm and sunny."),
    Message::user("I like seafood and old trams."),
];
let request = TextRequest::messages(provider.model("gpt-5.4-mini"), messages.clone())
    .reasoning(opencode_ai::ReasoningEffort::Low);

assert!(client.can_compact(&request, CompactionMechanism::Trigger));
// A streamed checkpoint: one encrypted CompactionPart, not a replacement window. You choose what history to keep.
let result = client.compact_checkpoint(request.clone()).await?;
let mut next = request;
next.messages = vec![
    Message::assistant_parts([AssistantContentPart::Compaction(result.checkpoint)]),
    messages[2].clone(),
    Message::user("What is my name?"),
];
let answer = client.generate(next).await?.message.text();
```

## Prompt caching

Prompt caching is enabled by default (`CachePolicy::Auto`). Opt out with `CachePolicy::None`, or configure per-target breakpoints and lifetimes with `CachePolicy::Custom(CachePolicyObject { ... })` (see `examples/providers_anthropic_cache.rs`):

<!-- example: providers_anthropic_cache#anthropic-cache -->
```rust
let model = anthropic::Anthropic::from_env()
    .api_key("fixture")
    .model("claude-haiku-4-5-20251001");

let req = TextRequest::prompt(model, "Say hi.")
    .system_parts([SystemPart::new(SENTENCE.repeat(250)).cache(CacheHint::ephemeral())])
    .cache(CachePolicy::None)
    .max_tokens(16)
    .temperature(0.0);

// First call writes the cache; second identical call reads it back.
let _first = client.generate(req.clone()).await?;
let second = client.generate(req).await?;
let cache_read = second
    .usage
    .and_then(|u| u.cache_read_input_tokens)
    .unwrap_or(0);
```

## Providers & Cargo features

Models come only from providers. Built-in providers expose typed handles (such as `OpenAi::from_env()`, `Anthropic::from_env()`, `Google::from_env()`) whose modality accessors only exist for the kinds that provider serves, gated behind per-provider Cargo features. Public event, response, and options enums as well as open config structs are marked `#[non_exhaustive]` so new variants and fields can be added without breaking callers:

<!-- example: providers_built_in#providers -->
```rust
// Without `api_key(...)`, each provider reads its environment variables
// (OPENAI_API_KEY, ANTHROPIC_API_KEY, GEMINI_API_KEY, ...) when a request is sent.
let provider = match key {
    Some(k) => openai::OpenAi::from_env().api_key(k),
    None => openai::OpenAi::from_env(),
};
let gpt = provider.model("gpt-4.1-mini"); // default language API: Responses
let chat = provider.model_with("gpt-4.1-mini", ModelDefinition::api("chat-completions"))?;
let claude = match key {
    Some(k) => anthropic::Anthropic::from_env().api_key(k),
    None => anthropic::Anthropic::from_env(),
}
.model("claude-haiku-4-5");
let gemini = match key {
    Some(k) => google::Google::from_env().api_key(k),
    None => google::Google::from_env(),
}
.model("gemini-2.5-flash");

// A `Secret` prints as "<redacted>" in Debug, Display and Serialize.
let secret = Secret::new(
    key.map(str::to_owned)
        .unwrap_or_else(|| std::env::var("OPENAI_API_KEY").unwrap_or_default()),
);
let keyed = openai::OpenAi::from_env()
    .api_key(secret)
    .model("gpt-4.1-mini");

// Provider-level headers apply to every model built from that provider.
let with_header = provider
    .clone()
    .header("x-application", "examples")
    .model("gpt-4.1-mini");
```

Define a custom provider with `Provider::builder` and reusable wire APIs from `opencode_ai::apis`:

<!-- example: providers_provider_make#provider-make -->
```rust
// A provider from plain data, serving the built-in Chat Completions API against any compatible host.
let mut local = Provider::builder("my-openai")
    .base_url("https://api.openai.com/v1")
    .auth(AuthSource::bearer_env(["OPENAI_API_KEY"]))
    .api(apis::chat_completions())
    .build()?;
if let Some(key) = api_key {
    local = local.api_key(key);
}
let model = local.try_model("gpt-4.1-mini")?;

// `api.with` copies an API with what one host changes.
let mut proxied = Provider::builder("proxy")
    .auth(AuthSource::bearer_env(["OPENAI_API_KEY"]))
    .api(apis::chat_completions().with(|o| {
        o.base_url = Some("https://api.openai.com/v1".into());
    }))
    .build()?;
if let Some(key) = api_key {
    proxied = proxied.api_key(key);
}

let answers = vec![
    client
        .text(TextRequest::prompt(
            model,
            "Reply with the single word: one.",
        ))
        .await?,
    client
        .text(TextRequest::prompt(
            proxied.try_model("gpt-4.1-mini")?,
            "Reply with the single word: two.",
        ))
        .await?,
];
```

### Feature flags

`default` enables a lean core: `rustls-ring`, `openai`, `anthropic`, `google`, `openai-compatible`, and `catalog`.

| Category | Features |
| --- | --- |
| **Bundles** | `all-providers`, `all-media`, `full` (`rustls-ring` + `catalog` + `all-providers` + `all-media` + `websocket` + `experimental`) |
| **Opt-in capabilities** | `testing` (enables `opencode_ai::testing`: `TestLlm`, `TestClient`, `compile_request`) |
| **Transport & TLS** | `reqwest-transport`, `rustls-ring` *(default)*, `native-tls`, `websocket`, `catalog` *(default)* |
| **Modalities** | `image`, `video`, `speech`, `transcription`, `embedding`, `decision`, `experimental` *(Cloudflare Clairic extraction, realtime session negotiation)* |
| **Built-in providers** | `openai` *(default)*, `anthropic` *(default)*, `google` *(default)*, `openai-compatible` *(default)*, `alibaba`, `amazon-bedrock`, `anthropic-compatible`, `assemblyai`, `azure`, `baseten`, `byteplus`, `cartesia`, `cerebras`, `cloudflare-ai-gateway`, `cloudflare-workers-ai`, `cohere`, `deepgram`, `deepinfra`, `deepseek`, `digitalocean`, `elevenlabs`, `fireworks`, `google-vertex`, `groq`, `meta`, `minimax`, `mistral`, `moonshot`, `openai-responses`, `opencode`, `openrouter`, `togetherai`, `typesafe-ai`, `venice`, `vercel-ai-gateway`, `volcengine`, `xai`, `zai`, `zai-coding-plan` |

## Provider options & HTTP overlays

Closed, protocol-validated typed provider options attach via `.native(...)` (with `TextRequest::reasoning(...)` for portable reasoning), and `HttpOptions::body(serde_json::Value)` is the single raw JSON escape hatch deep-merged last:

<!-- example: http_overlays#native -->
```rust
let model = provider.model("gpt-4.1-mini");

// Typed provider options cover stable provider knobs; raw unmapped wire fields go through `http.body`.
let answer = client
    .text(
        TextRequest::prompt(model.clone(), "Say ok.")
            .native(OpenAiResponsesOptions::default().service_tier(ServiceTier::Default))
            .http(
                HttpOptions::default().body(json!({ "prompt_cache_retention": "in_memory" })),
            ),
    )
    .await?;
```

<!-- example: http_overlays#http -->
```rust
let overlaid = client
    .text(
        TextRequest::prompt(model, "Say ok.")
            .native(
                OpenAiResponsesOptions::default()
                    .service_tier(ServiceTier::Default)
                    .text_verbosity(TextVerbosity::Medium),
            )
            .http(
                HttpOptions::default()
                    .header("x-request-source", "examples") // merged over the provider's headers
                    .body(json!({ "metadata": { "example": "overlays" } })), // single raw-JSON escape hatch
            ),
    )
    .await?;
```

## Experimental

Enable the opt-in `experimental` Cargo feature for `opencode_ai::experimental` (Cloudflare Workers AI Clairic structured extraction and realtime session negotiation). Experimental APIs may change without compatibility guarantees.

## Testing

Enable the opt-in `testing` Cargo feature (`features = ["testing"]`) to use `opencode_ai::testing` (`TestLlm` for scripted language/compaction flows, `TestClient` for partial `Client` stubs, and `compile_request` to inspect wire payloads without sending), or plug a custom `Transport` into `Client::builder().transport(...)`:

<!-- example: testing_fake_fetch#fake-fetch -->
```rust
// Test any call offline by plugging a custom `Transport` into `Client::builder()`.
struct FakeTransport(Arc<Mutex<Vec<String>>>);

impl Transport for FakeTransport {
    fn send(
        &self,
        request: HttpRequest,
    ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
        let body =
            String::from_utf8_lossy(request.body.as_deref().unwrap_or_default()).into_owned();
        self.0.lock().unwrap().push(body);
        Box::pin(async {
            let events = [
                json!({
                    "type": "response.output_item.added",
                    "output_index": 0,
                    "item": { "type": "message", "id": "msg_1", "role": "assistant", "status": "in_progress", "content": [] }
                }),
                json!({
                    "type": "response.output_text.delta",
                    "item_id": "msg_1",
                    "output_index": 0,
                    "content_index": 0,
                    "delta": "Hello!"
                }),
                json!({
                    "type": "response.completed",
                    "response": { "id": "resp_1", "status": "completed", "output": [], "usage": null }
                }),
            ];
            let sse: String = events
                .iter()
                .map(|event| format!("data: {event}\n\n"))
                .collect();
            let mut headers = BTreeMap::new();
            headers.insert("content-type".into(), "text/event-stream".into());
            Ok(HttpResponse {
                status: 200,
                headers,
                body: Box::pin(futures_util::stream::iter(vec![Ok(Bytes::from(sse))])),
            })
        })
    }
}

let sent = Arc::new(Mutex::new(Vec::new()));
let client = Client::builder()
    .transport(Arc::new(FakeTransport(Arc::clone(&sent))))
    .build()?;
let answer = client
    .text(TextRequest::prompt(
        openai::OpenAi::from_env()
            .api_key("test")
            .model("gpt-4.1-mini"),
        "Hi",
    ))
    .await?;
```

## Running examples & tests

All 54 examples in `crates/opencode-ai/examples/` carry `#[cfg(test)]` tests that replay the shared cassettes in `packages/ai/test/fixtures/recordings/` offline with no API keys required. The workspace test suite also includes `tear-pbt` property tests (`src/property_tests.rs` and `tests/protocol_properties.rs`) verifying decoder invariance across arbitrary chunk boundaries:

```bash
cargo test --locked --workspace --all-features --examples
cargo test --locked --workspace --all-features
```

Every `<!-- quickstart: <region> -->` and `<!-- example: <name>#<region> -->` block in this README is compile-checked and verified against `crates/opencode-ai-replay/tests/readme_snippets.rs` and `crates/opencode-ai/examples/<name>.rs`. See `packages/ai-rs/AGENTS.md` for fuzzing (`packages/ai-rs/fuzz/`) and the crates.io trusted-publishing release workflow (`.github/workflows/release-ai-rs.yml`).

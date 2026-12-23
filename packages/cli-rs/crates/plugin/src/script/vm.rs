//! One confined psychoscript activation on the UI thread, driven as one never-returning run by an inbox pump.
//!
//! A plugin's ES modules (`opencode:entry`, `opencode:plugin`, and the plugin's files) are lowered and compiled once by
//! psychoscript-std's module system off the UI thread into a shared [`Compiled`] program. Each [`Activation`] starts
//! one `'static` run with `Runtime::offload(false)` so every compute stretch runs directly on the UI thread under
//! `Clock::ThreadCpu` and a reachable-heap cap.
//!
//! The host functions are made once per build and reach the activation that runs them through [`RUNNING`]. Each run
//! gets them as the global `__opencode_host`, which `opencode:plugin` takes and seals (`seal`) before any module of the
//! plugin runs, so the plugin reaches them only through the prelude. Each one but `next`, which only the prelude holds,
//! is direct: it reads the program's arguments in place and copies them within the crossing bounds
//! ([`value::Crossing`]), so a shared DAG or a sparse array is refused before the host builds it.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use oxc_allocator::Allocator;
use oxc_parser::ParseOptions;
use oxc_span::SourceType;
use psychoscript::{
    Clock, CompiledModule, Diagnostic, DiagnosticKind, HostCtx, HostFunction, HostResult, HostValue, Interrupted,
    Limits, ProgramOptions, Run, RunOutcome, Runtime, Val,
};
use psychoscript_std::modules::{LoadedModule, ModuleError, ModuleLoader, Modules};

use super::{asi, regex, value};

/// The heap a script activation may hold, in psychoscript's reachable-bytes size model.
pub const MEMORY: usize = 32 << 20;

#[cfg(test)]
thread_local! {
    static MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn made() -> usize {
    MADE.with(std::cell::Cell::get)
}

thread_local! {
    static IDLE_HEAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The activation whose run this thread drives, for the host functions it calls.
    static RUNNING: RefCell<Option<Arc<Mutex<Shared>>>> = const { RefCell::new(None) };
}

/// Runs `start` with each activation it starts measuring its heap at its waits for the host, so `heap_bytes` reads an
/// idle heap. Activations don't measure otherwise: psychoscript measures again once a run allocated a sixteenth of what
/// it last measured, which for a plugin's small heap is nearly every call.
pub(crate) fn measuring_idle_heap<R>(start: impl FnOnce() -> R) -> R {
    IDLE_HEAP.set(true);
    let started = start();
    IDLE_HEAP.set(false);
    started
}

const OUTPUT: usize = 64 << 10;
// The 1 MiB sources cap plus headroom for the synthetic `opencode:entry`.
const MAX_SOURCE_BYTES: usize = crate::source::SOURCES as usize + 4096;
// Slightly above `value::MAX_DEPTH` so the pump's call envelope fits alongside a 128-level value.
pub(super) const VALUE_DEPTH: usize = value::MAX_DEPTH + 2;
// Matches `MEMORY` so large errors/logs cross to be cut by the host while shared string DAGs stop before host OOM.
pub(super) const VALUE_STRING_BYTES: usize = MEMORY;
// Slack so `done(token, value)` does not eat into the contract value's parts budget.
pub(super) const VALUE_NODES_SLACK: usize = 16;

const ENTRY_MODULE: &str = "opencode:entry";
const PLUGIN_MODULE: &str = "opencode:plugin";
/// The run's global the prelude takes the host functions from.
const HOST_GLOBAL: &str = "__opencode_host";
/// psychoscript-std's module host global, which `seal` keeps only `lookup` and `eval` of.
const MODULE_HOST_GLOBAL: &str = "__ps_mod_host";

/// The host's half of a plugin: the functions the prelude takes, and the globals every run gets. Both are made once per
/// build; a function finds its activation through [`RUNNING`].
#[derive(Default)]
pub(crate) struct HostBindings {
    pub(crate) globals: Vec<(String, HostValue)>,
    pub(crate) internal: Vec<(String, HostValue)>,
}

#[derive(Clone)]
pub(crate) struct Compiled {
    id: String,
    runtime: Runtime,
    compiled: psychoscript::Compiled,
}

impl Compiled {
    /// Links, screens and compiles the `.js` and `.ts` files in `sources` that `entry` imports, against `prelude`;
    /// psychoscript erases a `.ts` file's types.
    pub(crate) fn new(
        sources: &crate::source::Sources,
        id: &str,
        entry: &str,
        prelude: &str,
        bindings: HostBindings,
    ) -> Result<Self, String> {
        let _ = sources.text(entry)?;
        Self::linking(sources, id, &entry_source(entry), prelude, bindings)
    }

    /// As [`Compiled::new`], from the entry program `entry`.
    pub(super) fn linking(
        sources: &crate::source::Sources,
        id: &str,
        entry: &str,
        prelude: &str,
        bindings: HostBindings,
    ) -> Result<Self, String> {
        let modules = Arc::default();
        let host = pump(id, &modules).into_iter().chain(bindings.internal).map(|(k, v)| (k.into(), v)).collect();
        let mut globals = bindings.globals;
        globals.push((HOST_GLOBAL.to_owned(), HostValue::Object(host)));
        let open =
            Open { sources: sources.clone(), screened: HashMap::new(), refused: None, prelude: prelude.to_owned() };
        let loader = Arc::new(PluginLoader { open: Mutex::new(Some(open)), modules });
        let system = Modules::from_arc(loader.clone());
        let runtime = Runtime::make()
            .offload(false)
            .limits(Limits { max_source_bytes: Some(MAX_SOURCE_BYTES), ..Limits::default() })
            .extension(system.clone())
            .globals(move |run| {
                with_running(|shared| shared.run = Some(run.clone()));
                globals.clone()
            });
        let compiled = system
            .prepare_entry_with(&runtime, entry, ENTRY_MODULE, false)
            .map_err(|error| match lock(&loader.open).as_mut().and_then(|open| open.refused.take()) {
                Some(why) => crate::report::format(id, &why, []),
                None => module_error(id, error),
            })
            .and_then(|prepared| prepared.compile(&runtime).map_err(|d| format_diagnostic(id, &d, None)));
        // The build loaded every module the plugin has: a load after it (`__ps_mod_host.lookup`, `import()`) would
        // compile on the UI thread, and is refused. Its compiled modules keep the code `rawLocate` searches.
        lock(&loader.open).take();
        Ok(Self { id: id.to_owned(), runtime, compiled: compiled? })
    }

    /// The memory a run of the program allocates once its top level ran: its heap, code, strings and tables.
    #[cfg(test)]
    pub(super) fn allocated_bytes(&self) -> psychoscript::AllocatedBytes {
        self.runtime.session(&self.compiled, &ProgramOptions::default()).0.allocated_bytes()
    }
}

/// Answers a plugin's imports while it is built: its own `.js` and `.ts` files by their path, and `opencode:plugin`.
struct PluginLoader {
    open: Mutex<Option<Open>>,
    modules: Arc<Mutex<Vec<CompiledModule>>>,
}

/// What a build loads from, dropped once it is done.
struct Open {
    sources: crate::source::Sources,
    /// Each file imported so far, screened ([`screened`]) once: a file no module imports, such as a TUI module beside
    /// the plugin, is not.
    screened: HashMap<String, String>,
    /// Why the screen refused a file, which the build reports as it is rather than as a failed import.
    refused: Option<String>,
    prelude: String,
}

impl ModuleLoader for PluginLoader {
    fn load(&self, referrer: Option<&str>, specifier: &str) -> Result<Option<LoadedModule>, String> {
        let mut open = lock(&self.open);
        let Some(open) = open.as_mut() else {
            return Err(format!("{specifier} cannot load after the plugin is built"));
        };
        if specifier == PLUGIN_MODULE {
            let code = open.prelude.clone();
            return Ok(Some(LoadedModule::Source { id: PLUGIN_MODULE.into(), code, typescript: false }));
        }
        let from = referrer.and_then(|at| at.rsplit_once('/')).map_or("", |(dir, _)| dir);
        let path = specifier
            .strip_prefix("./")
            .or_else(|| specifier.starts_with("../").then_some(specifier))
            .and_then(|rest| join(from, rest))
            .filter(|path| (path.ends_with(".js") || path.ends_with(".ts")) && open.sources.files.contains_key(path));
        let Some(path) = path else {
            return Err(format!("{specifier} is not one of the plugin's .js or .ts files or opencode:plugin"));
        };
        let code = match open.screened.get(&path) {
            Some(code) => code.clone(),
            None => match open.sources.text(&path).and_then(|text| screened(&path, text)) {
                Ok(code) => open.screened.entry(path.clone()).or_insert(code).clone(),
                Err(why) => {
                    open.refused.get_or_insert_with(|| why.clone());
                    return Err(why);
                }
            },
        };
        Ok(Some(LoadedModule::Source { typescript: path.ends_with(".ts"), id: path, code }))
    }

    fn on_compiled(&self, id: &str, module: &CompiledModule, _: bool) {
        if id != PLUGIN_MODULE {
            lock(&self.modules).push(module.clone());
        }
    }
}

/// `rest` relative to the directory `dir`, or `None` past the plugin's root.
fn join(dir: &str, rest: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|part| !part.is_empty()).collect();
    for part in rest.split('/') {
        match part {
            "." | "" => {}
            ".." => drop(parts.pop()?),
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

fn module_error(id: &str, error: ModuleError) -> String {
    match error {
        ModuleError::Load { referrer, message, .. } => {
            crate::report::format(id, &format!("{}: {message}", referrer.as_deref().unwrap_or(ENTRY_MODULE)), [])
        }
        ModuleError::Parse { name, diagnostic } | ModuleError::Compile { name, diagnostic } => {
            format_diagnostic(id, &diagnostic, Some(&name))
        }
        other => crate::report::format(id, &other.to_string(), []),
    }
}

/// Screens a plugin file and guards its statements for the module system, from one parse with psychoscript-std's
/// options. A file that does not parse goes on as it is, for the module system to report.
fn screened(path: &str, code: &str) -> Result<String, String> {
    regex::bounded(path, code)?;
    let allocator = Allocator::default();
    let options = ParseOptions { allow_return_outside_function: true, ..ParseOptions::default() };
    let source = if path.ends_with(".ts") { SourceType::ts().with_module(true) } else { SourceType::mjs() };
    let parsed = oxc_parser::Parser::new(&allocator, code, source).with_options(options).parse();
    if parsed.fatal_error || parsed.diagnostics.errors().next().is_some() {
        return Ok(code.to_owned());
    }
    regex::screen(path, code, &parsed.program)?;
    Ok(asi::guard(code, &parsed.program).into_owned())
}

/// The entry program: it imports `opencode:plugin` first, so the prelude takes the host functions before any module of
/// the plugin runs, then runs the plugin from `entry`.
fn entry_source(entry: &str) -> String {
    let specifier = serde_json::to_string(&format!("./{entry}")).unwrap_or_else(|_| format!("{entry:?}"));
    let file = serde_json::to_string(entry).unwrap_or_else(|_| format!("{entry:?}"));
    format!("import {{ start }} from \"{PLUGIN_MODULE}\"\nimport entry from {specifier}\nawait start(entry, {file})\n")
}

/// The host functions every build has: the pump (`next`, `ready`, `done`, `fail`), `rawLocate`, which searches the
/// plugin's compiled `modules`, and `seal`.
fn pump(id: &str, modules: &Arc<Mutex<Vec<CompiledModule>>>) -> [(String, HostValue); 6] {
    let next = HostFunction::new_async(|_, _| Next(RUNNING.with_borrow(Clone::clone))).idempotent();
    let ready = direct(|_| {
        with_running(|shared| shared.ready = true);
        Ok(HostValue::Undefined)
    });
    let done = direct(|args| {
        let token = args.first().and_then(HostValue::as_f64).map_or(0, |n| n as u64);
        let value = args.get(1).cloned().unwrap_or_default();
        with_running(|shared| {
            if token != 0 && shared.current_token == Some(token) {
                shared.answer = Some(Answer::Done(value));
            }
        });
        Ok(HostValue::Undefined)
    });
    let id = id.to_owned();
    let fail = direct(move |args| {
        let token = args.first().and_then(HostValue::as_f64).map_or(0, |n| n as u64);
        let text = |at: usize| args.get(at).map(lossy_string).unwrap_or_default();
        let formatted = format_js_error(&id, &text(1), &text(2), &text(3));
        with_running(|shared| {
            if token != 0 && shared.current_token == Some(token) {
                shared.answer = Some(Answer::Fail(formatted));
            } else {
                shared.unhandled.get_or_insert(formatted);
            }
        });
        Ok(HostValue::Undefined)
    });
    let modules = modules.clone();
    let locate = direct(move |args| {
        let snippet = args.first().and_then(HostValue::as_str).unwrap_or("");
        Ok(locate_unique(&lock(&modules), snippet).map_or(HostValue::Undefined, HostValue::from))
    });
    [("next", next), ("ready", ready), ("done", done), ("fail", fail), ("rawLocate", locate), ("seal", seal())]
        .map(|(name, f)| (name.to_owned(), HostValue::from(f)))
}

/// Takes the host functions from the plugin once the prelude holds them: their global is cleared, and psychoscript-std's
/// module host keeps only `lookup` and `eval`, as `value`, for a module no plugin has, copies its argument unbounded.
/// A run gets its globals again when it resumes, which an activation never does.
fn seal() -> HostFunction {
    HostFunction::direct(|ctx, _| {
        ctx.set_global(HOST_GLOBAL, Val::undefined())?;
        let modules = ctx.get_global(MODULE_HOST_GLOBAL)?;
        let kept = ctx.object();
        for name in ["lookup", "eval"] {
            let function = ctx.get(modules, name)?;
            ctx.set(kept, name, function)?;
        }
        ctx.freeze(kept);
        ctx.set_global(MODULE_HOST_GLOBAL, kept)?;
        Ok(Val::undefined())
    })
}

/// A host function the program calls with its own values: they cross within [`value::Crossing`] before `f` reads
/// them, and its value is made in place. A value past the bounds is refused ([`refuse`]).
pub(crate) fn direct(f: impl Fn(&[HostValue]) -> HostResult + Send + Sync + 'static) -> HostFunction {
    direct_mapped(f, value::to_val)
}

/// As [`direct`], building the returned [`Val`] with `encode` (used for deep-frozen cached snapshots).
pub(crate) fn direct_mapped<T>(
    f: impl Fn(&[HostValue]) -> Result<T, HostValue> + Send + Sync + 'static,
    encode: impl for<'a> Fn(&mut HostCtx<'a>, &T) -> Result<Val<'a>, Val<'a>> + Send + Sync + 'static,
) -> HostFunction {
    HostFunction::direct(move |ctx, args| {
        if let Some(reason) = with_running(|shared| shared.refused.clone()).flatten() {
            return Err(ctx.error(&reason));
        }
        let mut crossing = value::crossing();
        let mut copied = Vec::with_capacity(args.len());
        for at in 0..args.len() {
            match crossing.copy(ctx, args.get(at), 0) {
                Ok(arg) => copied.push(arg),
                Err(value::Uncopied::Refused(value::Error::Limit(reason))) => return Err(thrown(ctx, refuse(reason))),
                Err(value::Uncopied::Refused(value::Error::Message(reason))) => return Err(ctx.type_error(&reason)),
                Err(value::Uncopied::Threw(error)) => return Err(error),
            }
        }
        match f(&copied) {
            Ok(made) => encode(ctx, &made),
            Err(error) => Err(thrown(ctx, error)),
        }
    })
}

/// What a host function's `Err` throws in the program.
fn thrown<'a>(ctx: &mut HostCtx<'a>, error: HostValue) -> Val<'a> {
    let error = match error {
        HostValue::Interrupt => {
            let reason = with_running(|shared| shared.refused.clone()).flatten().unwrap_or_default();
            return ctx.error(&reason);
        }
        HostValue::Located(error) | HostValue::Error(error) => error,
        other => return value::to_val(ctx, &other).unwrap_or_else(|thrown| thrown),
    };
    let made = ctx.error(&error.message.to_string_lossy());
    if error.name != "Error" {
        let name = ctx.string(&error.name.to_string_lossy());
        let _ = ctx.set(made, "name", name);
    }
    made
}

/// Refuses the running activation for `reason`: the call throws it, every later host call throws it again, and the run
/// stops at its next wait for the host. Returns the `Err` a host function gives for it.
pub(crate) fn refuse(reason: impl Into<String>) -> HostValue {
    with_running(|shared| shared.refused.get_or_insert_with(|| reason.into()).clone());
    HostValue::Interrupt
}

/// The registration whose call or task the running activation runs.
pub(crate) fn running() -> String {
    with_running(|shared| shared.running.clone()).unwrap_or_default()
}

fn with_running<R>(f: impl FnOnce(&mut Shared) -> R) -> Option<R> {
    RUNNING.with_borrow(|running| running.as_ref().map(|shared| f(&mut lock(shared))))
}

/// Makes `shared` the running activation until dropped, restoring the one it interrupted.
struct Driving(Option<Arc<Mutex<Shared>>>);

impl Driving {
    fn new(shared: &Arc<Mutex<Shared>>) -> Self {
        Self(RUNNING.with_borrow_mut(|running| running.replace(shared.clone())))
    }
}

impl Drop for Driving {
    fn drop(&mut self) {
        RUNNING.with_borrow_mut(|running| *running = self.0.take());
    }
}

#[derive(Debug)]
pub(crate) enum CallOutcome {
    Done(HostValue),
    Waiting,
}

enum Answer {
    Done(HostValue),
    Fail(String),
}

#[derive(Default)]
struct Shared {
    inbox: VecDeque<HostValue>,
    waker: Option<Waker>,
    idle: bool,
    ready: bool,
    next_token: u64,
    current_token: Option<u64>,
    answer: Option<Answer>,
    unhandled: Option<String>,
    refused: Option<String>,
    run: Option<Run>,
    /// The registration whose call or task runs, named in a budget's message: `command hello.greet`.
    running: String,
}

impl Shared {
    fn push(&mut self, message: Vec<HostValue>) {
        self.inbox.push_back(HostValue::Array(message.into_iter().map(Some).collect()));
        self.idle = false;
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }
}

struct Next(Option<Arc<Mutex<Shared>>>);

impl Future for Next {
    type Output = HostResult;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<HostResult> {
        let Some(shared) = &self.0 else { return Poll::Ready(Err(HostValue::Interrupt)) };
        let mut shared = lock(shared);
        if shared.refused.is_some() {
            return Poll::Ready(Err(HostValue::Interrupt));
        }
        match shared.inbox.pop_front() {
            Some(value) => Poll::Ready(Ok(value)),
            None => {
                shared.idle = true;
                shared.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

type RunFuture = Pin<Box<dyn Future<Output = Result<RunOutcome, Interrupted>> + 'static>>;

pub(crate) struct Activation {
    id: String,
    slice_ms: u64,
    memory: usize,
    shared: Arc<Mutex<Shared>>,
    run: Option<RunFuture>,
}

impl Activation {
    /// Starts a new activation, running module top-levels and `setup` synchronously up to the first `await next()`.
    pub(crate) fn start(compiled: &Compiled, limit: Duration, memory: usize) -> Result<Self, String> {
        #[cfg(test)]
        MADE.with(|made| made.set(made.get() + 1));
        let slice_ms = limit.as_millis().clamp(1, u128::from(u64::MAX)) as u64;
        let limits = Limits {
            timeout_ms: None,
            slice_ms: Some(slice_ms),
            clock: Clock::ThreadCpu,
            max_heap_bytes: Some((memory as u64).max(1)),
            max_output_bytes: Some(OUTPUT),
            max_value_depth: Some(VALUE_DEPTH),
            max_source_bytes: Some(MAX_SOURCE_BYTES),
            max_steps: None,
        };
        let shared = Arc::new(Mutex::new(Shared { running: "setup".to_owned(), ..Shared::default() }));
        let _driving = Driving::new(&shared);
        let runtime = compiled.runtime.clone().measure_heap(IDLE_HEAP.get()).limits(limits);
        let program = runtime.program(&compiled.compiled, &ProgramOptions::default());
        let mut activation = Self {
            id: compiled.id.clone(),
            slice_ms,
            memory,
            shared,
            run: Some(Box::pin(program.run_resumable_async())),
        };
        let polled = activation.poll_until_idle();
        if let Some(err) = lock(&activation.shared).unhandled.take() {
            activation.run = None;
            return Err(err);
        }
        polled?;
        if !lock(&activation.shared).ready {
            activation.run = None;
            return Err(format!("{}: plugin setup did not finish", activation.id));
        }
        Ok(activation)
    }

    /// Calls handler `handler`, which the registration `running` holds, with `args`.
    pub(crate) fn call(&mut self, handler: u32, running: &str, args: Vec<HostValue>) -> Result<CallOutcome, String> {
        {
            let mut shared = lock(&self.shared);
            running.clone_into(&mut shared.running);
            shared.next_token += 1;
            let token = shared.next_token;
            let message = [HostValue::Number(token as f64), HostValue::Number(f64::from(handler))];
            shared.push(message.into_iter().chain(args).collect());
            shared.current_token = Some(token);
            shared.answer = None;
            shared.unhandled = None;
        }
        let polled = self.poll_until_idle();
        let mut shared = lock(&self.shared);
        shared.current_token = None;
        let answer = shared.answer.take();
        let unhandled = shared.unhandled.take();
        drop(shared);
        polled?;
        if let Some(err) = unhandled {
            self.run = None;
            return Err(err);
        }
        match answer {
            Some(Answer::Done(value)) => Ok(CallOutcome::Done(value)),
            Some(Answer::Fail(report)) => {
                self.run = None;
                Err(report)
            }
            None => Ok(CallOutcome::Waiting),
        }
    }

    pub(crate) fn call_sync(
        &mut self,
        handler: u32,
        running: &str,
        args: Vec<HostValue>,
        kind: &str,
    ) -> Result<HostValue, String> {
        match self.call(handler, running, args)? {
            CallOutcome::Done(value) => Ok(value),
            CallOutcome::Waiting => {
                self.run = None;
                Err(format!("{}: a {kind} cannot wait", self.id))
            }
        }
    }

    /// Settles the wait `wait` that a task of `running` started, `[ok, value or message, error name]`, and polls the
    /// run until idle.
    pub(crate) fn settle(&mut self, wait: u64, running: &str, outcome: [HostValue; 3]) -> Result<(), String> {
        {
            let mut shared = lock(&self.shared);
            running.clone_into(&mut shared.running);
            let message = [HostValue::Number(0.0), HostValue::Number(-1.0), HostValue::Number(wait as f64)];
            shared.push(message.into_iter().chain(outcome).collect());
            shared.current_token = None;
            shared.answer = None;
            shared.unhandled = None;
        }
        let polled = self.poll_until_idle();
        let unhandled = lock(&self.shared).unhandled.take();
        polled?;
        if let Some(err) = unhandled {
            self.run = None;
            return Err(err);
        }
        Ok(())
    }

    pub(crate) fn heap_bytes(&self) -> Option<u64> {
        lock(&self.shared).run.as_ref().and_then(Run::heap_bytes)
    }

    fn poll_until_idle(&mut self) -> Result<(), String> {
        let Some(run) = self.run.as_mut() else {
            return Err(format!("{}: the script plugin has ended", self.id));
        };
        let _driving = Driving::new(&self.shared);
        let mut cx = Context::from_waker(Waker::noop());
        // With `offload(false)` and `next()` as the only async host function, one poll drives the entire stretch and
        // its promise microtasks on this thread until `next()` waits on an empty inbox.
        let polled = run.as_mut().poll(&mut cx);
        let refused = lock(&self.shared).refused.take();
        if let Some(reason) = refused {
            self.run = None;
            return Err(crate::report::format(&self.id, &reason, []));
        }
        match polled {
            Poll::Pending if lock(&self.shared).idle => Ok(()),
            Poll::Pending => {
                self.run = None;
                Err(format!("{}: the script plugin waited on an unknown async call", self.id))
            }
            Poll::Ready(ended) => {
                self.run = None;
                Err(match ended {
                    Ok(RunOutcome::Done(outcome)) => match outcome.result {
                        Err(diag) => match self.budget(&diag.kind) {
                            Some(stopped) => {
                                let running = lock(&self.shared).running.clone();
                                crate::report::format(&self.id, &format!("{running}: {stopped}"), [])
                            }
                            None => format_diagnostic(&self.id, &diag, None),
                        },
                        Ok(_) => format!("{}: the script plugin exited unexpectedly", self.id),
                    },
                    Ok(RunOutcome::Suspended(_)) => format!("{}: the script plugin suspended unexpectedly", self.id),
                    Err(Interrupted) => format!("{}: the script plugin was interrupted", self.id),
                })
            }
        }
    }

    /// What a budget that stopped the run says; the stop has no frame.
    fn budget(&self, kind: &DiagnosticKind) -> Option<String> {
        Some(match kind {
            DiagnosticKind::SliceExceeded => {
                format!("used over {} ms of CPU: stopped by the script budget", self.slice_ms)
            }
            DiagnosticKind::MemoryLimitExceeded => {
                let cap = if self.memory >= (1 << 20) && self.memory.is_multiple_of(1 << 20) {
                    format!("{} MiB", self.memory >> 20)
                } else {
                    format!("{} bytes", self.memory)
                };
                format!("out of memory: an allocation went past its {cap} script heap cap")
            }
            _ => return None,
        })
    }
}

/// Formats a diagnostic located in `module`, a build's, or else at its first frame in the plugin's code.
pub(crate) fn format_diagnostic(id: &str, diag: &Diagnostic, module: Option<&str>) -> String {
    let raw = diag.message_lossy();
    // psychoscript ends a diagnostic's message with its stack, as Node prints an uncaught error.
    let (head, stack) = raw.find("\n    at ").map_or((raw.as_str(), ""), |at| (&raw[..at], &raw[at + 1..]));
    let frames = parse_stack_frames(stack);
    let loc = match (module, diag.location) {
        (Some(module), Some((line, col))) => Some(format!("{module}:{line}:{col}")),
        _ => frames.first().map(|(loc, _)| loc.clone()),
    };
    let body = strip_location_suffix(head, diag.location);
    let message = match loc {
        Some(loc) => format!("{loc}: {body}"),
        None => body.to_owned(),
    };
    crate::report::format(id, &message, frames.iter().map(|(_, f)| f.as_str()))
}

pub(crate) fn format_js_error(id: &str, name: &str, message: &str, stack: &str) -> String {
    let frames = parse_stack_frames(stack);
    let headline = match (name.is_empty(), message.is_empty()) {
        (true, _) => message.to_owned(),
        (false, true) => name.to_owned(),
        (false, false) => format!("{name}: {message}"),
    };
    let header = match frames.first() {
        Some((loc, _)) => format!("{loc}: {headline}"),
        None => headline,
    };
    crate::report::format(id, &header, frames.iter().map(|(_, f)| f.as_str()))
}

fn parse_stack_frames(stack: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in stack.lines() {
        let Some(rest) = line.trim().strip_prefix("at ") else { continue };
        let (func, loc) = match rest.strip_suffix(')').and_then(|s| s.rsplit_once(" (")) {
            Some((func, loc)) => (Some(func), loc),
            None => (None, rest),
        };
        if is_host_location(loc) {
            continue;
        }
        let formatted = match func {
            Some(func) if !func.is_empty() => format!("{loc}: in function '{func}'"),
            _ => loc.to_owned(),
        };
        out.push((loc.to_owned(), formatted));
    }
    out
}

/// Whether `loc` is in the host's code: `opencode:*`, psychoscript-std's module runtime, or the entry program, which
/// alone has no name.
fn is_host_location(loc: &str) -> bool {
    loc.starts_with("opencode:") || loc.starts_with("std:") || !(loc.contains(".js:") || loc.contains(".ts:"))
}

fn strip_location_suffix(msg: &str, location: Option<(u32, u32)>) -> &str {
    let Some((line, col)) = location else { return msg };
    msg.strip_suffix(&format!(" (line {line}, col {col})")).unwrap_or(msg)
}

/// Returns `"<path>:<line>:<col>"` when `snippet` appears exactly once across the compiled `modules`, whose lowered
/// code keeps each line where the plugin wrote it, after its prologue.
fn locate_unique(modules: &[CompiledModule], snippet: &str) -> Option<String> {
    if snippet.is_empty() {
        return None;
    }
    let mut found: Option<(&CompiledModule, usize)> = None;
    for module in modules {
        let mut matches = module.code().match_indices(snippet);
        if let Some((offset, _)) = matches.next() {
            if found.is_some() || matches.next().is_some() {
                return None;
            }
            found = Some((module, offset));
        }
    }
    let (module, offset) = found?;
    let prefix = &module.code()[..offset];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1 - module.line_offset() as usize;
    let line_start = prefix.rfind('\n').map_or(0, |i| i + 1);
    let col = prefix[line_start..].encode_utf16().count() + 1;
    Some(format!("{}:{line}:{col}", module.name()))
}

fn lossy_string(value: &HostValue) -> String {
    match value {
        HostValue::String(s) => s.to_string_lossy().into_owned(),
        HostValue::Undefined | HostValue::Null => String::new(),
        other => other.to_json().map(|j| j.to_string()).unwrap_or_default(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

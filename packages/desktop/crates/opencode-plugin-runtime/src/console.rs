//! The Studio console's lines, as Roblox Studio's Output keeps them: every plugin's `console.log`,
//! `console.warn`, errors and reloads, newest last; a repeat of the last line counts up. The Debug
//! plugin draws them (`Console.Lines`) with its command bar (`Console.Eval`), which runs JS in
//! a plugin's live VM.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::Path;

use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{Data, JsFn, LogLevel, Reload, Script};

#[derive(Clone, Debug)]
pub struct Line {
    pub plugin: String,
    pub level: LogLevel,
    pub message: String,
    /// `file.{js,jsx,ts,tsx}:line` from the message, if it names one.
    pub at: Option<(String, u32)>,
    pub count: u32,
}

thread_local! {
    static LINES: RefCell<VecDeque<Line>> = const { RefCell::new(VecDeque::new()) };
    static VERSION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const TRUNCATED_SUFFIX: &str = "
… (truncated)";

fn cap_message(message: &str) -> std::borrow::Cow<'_, str> {
    if message.len() <= MAX_MESSAGE_BYTES {
        return std::borrow::Cow::Borrowed(message);
    }
    let mut end = MAX_MESSAGE_BYTES;
    while end > 0 && !message.is_char_boundary(end) {
        end -= 1;
    }
    let mut capped = String::with_capacity(end + TRUNCATED_SUFFIX.len());
    capped.push_str(&message[..end]);
    capped.push_str(TRUNCATED_SUFFIX);
    std::borrow::Cow::Owned(capped)
}

/// Adds a line from plugin `plugin`; a repeat of the last line counts up.
pub fn push(plugin: &str, level: LogLevel, message: &str) {
    let message = cap_message(message);
    #[cfg(not(target_arch = "wasm32"))]
    if level != LogLevel::Info {
        crate::tasks::log(format!("plugin {plugin}: {message}"));
    }
    LINES.with_borrow_mut(|lines| {
        if let Some(last) = lines.back_mut()
            && last.plugin == plugin
            && last.level == level
            && last.message == message.as_ref()
        {
            last.count += 1;
            return;
        }
        if lines.len() == 500 {
            lines.pop_front();
        }
        let at = location(&message);
        lines.push_back(Line {
            plugin: plugin.to_owned(),
            level,
            message: message.into_owned(),
            at,
            count: 1,
        });
    });
    VERSION.set(VERSION.get() + 1);
}

pub fn reloaded(plugin: &str, r: Reload) {
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
    #[cfg(not(target_arch = "wasm32"))]
    crate::tasks::log(format!(
        "plugin {plugin}: reloaded: compile {:.3} ms off the UI thread, swap {:.3} ms on it",
        ms(r.compile),
        ms(r.swap)
    ));
    push(
        plugin,
        LogLevel::Info,
        &format!(
            "Reloaded in {:.2} ms (compile {:.2} ms off the UI thread, swap {:.2} ms)",
            ms(r.compile) + ms(r.swap),
            ms(r.compile),
            ms(r.swap)
        ),
    );
}

/// Moves with every line written, and with Clear.
pub fn version() -> u64 {
    VERSION.get()
}

pub fn clear() {
    LINES.with_borrow_mut(VecDeque::clear);
    VERSION.set(VERSION.get() + 1);
}

/// Approximate heap bytes retained by the thread-local Studio console ring (`LINES`).
pub fn estimated_bytes() -> usize {
    LINES.with(|cell| {
        let Ok(lines) = cell.try_borrow() else {
            return 0;
        };
        let base = lines.capacity().saturating_mul(std::mem::size_of::<Line>());
        lines.iter().fold(base, |acc, line| {
            acc.saturating_add(line.plugin.capacity())
                .saturating_add(line.message.capacity())
                .saturating_add(line.at.as_ref().map_or(0, |(file, _)| file.capacity()))
        })
    })
}

/// Returns all buffered lines emitted by `plugin`, oldest first.
pub fn lines_for(plugin: &str) -> Vec<Line> {
    LINES.with_borrow(|lines| {
        lines
            .iter()
            .filter(|l| l.plugin == plugin)
            .cloned()
            .collect()
    })
}

/// Removes all buffered lines emitted by `plugin`.
pub fn clear_for(plugin: &str) {
    let removed = LINES.with_borrow_mut(|lines| {
        let before = lines.len();
        lines.retain(|l| l.plugin != plugin);
        lines.len() != before
    });
    if removed {
        VERSION.set(VERSION.get() + 1);
    }
}

/// The first `name.{js,jsx,ts,tsx}:line` in a message.
fn location(message: &str) -> Option<(String, u32)> {
    let (at, suffix_len) = [".js:", ".jsx:", ".ts:", ".tsx:"]
        .into_iter()
        .filter_map(|suffix| message.find(suffix).map(|pos| (pos, suffix.len())))
        .min_by_key(|&(pos, _)| pos)?;
    let start = message[..at]
        .char_indices()
        .rfind(|&(_, c)| c.is_whitespace() || matches!(c, '[' | '"' | '@' | '('))
        .map_or(0, |(i, c)| i + c.len_utf8());
    // Parse the line number from a borrowed slice of the message, not a collected `String`.
    let tail = &message[at + suffix_len..];
    let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
    Some((message[start..at + suffix_len - 1].to_owned(), tail[..digits].parse().ok()?))
}

/// Every line as `ConsoleLine` records, oldest first. `resolve_dir` returns a plugin's folder on
/// disk when it runs from one, used to build `file://` source links.
pub fn lines_with<'a>(mut resolve_dir: impl FnMut(&str) -> Option<&'a Path>) -> Data {
    lines_with_href(|plugin, file, line| {
        let path = resolve_dir(plugin)?.join(file);
        Some(format!("file://{}#L{line}", path.display()))
    })
}

/// Every line as typed `spec::ConsoleLine` records, oldest first, resolving each plugin's folder
/// on disk via `resolve_dir` to build `file://` source links without intermediate `Data::Map`s.
pub fn line_records_with<'a>(
    mut resolve_dir: impl FnMut(&str) -> Option<&'a Path>,
) -> Vec<opencode_plugin_spec::ConsoleLine> {
    line_records_with_href(|plugin, file, line| {
        let path = resolve_dir(plugin)?.join(file);
        Some(format!("file://{}#L{line}", path.display()))
    })
}

/// Every line as typed `spec::ConsoleLine` records, oldest first, using `source_href`.
pub fn line_records_with_href(
    mut source_href: impl FnMut(&str, &str, u32) -> Option<String>,
) -> Vec<opencode_plugin_spec::ConsoleLine> {
    LINES.with_borrow(|lines| {
        lines
            .iter()
            .map(|l| {
                let level = match l.level {
                    LogLevel::Error => opencode_plugin_spec::ConsoleLevel::Error,
                    LogLevel::Warn => opencode_plugin_spec::ConsoleLevel::Warn,
                    LogLevel::Info => opencode_plugin_spec::ConsoleLevel::Info,
                };
                let href = l
                    .at
                    .as_ref()
                    .and_then(|(file, line)| source_href(&l.plugin, file, *line));
                opencode_plugin_spec::ConsoleLine {
                    plugin: l.plugin.clone(),
                    level,
                    message: l.message.clone(),
                    file: l.at.as_ref().map(|(f, _)| f.clone()),
                    line: l.at.as_ref().map(|(_, n)| i64::from(*n)),
                    href,
                    count: i64::from(l.count),
                }
            })
            .collect()
    })
}

/// Every line as `ConsoleLine` records, oldest first, using `source_href(plugin, file, line)` to
/// build each line's optional `href` link.
pub fn lines_with_href(mut source_href: impl FnMut(&str, &str, u32) -> Option<String>) -> Data {
    LINES.with_borrow(|lines| {
        Data::List(
            lines
                .iter()
                .map(|l| {
                    let level = match l.level {
                        LogLevel::Error => "error",
                        LogLevel::Warn => "warn",
                        LogLevel::Info => "info",
                    };
                    let href = l
                        .at
                        .as_ref()
                        .and_then(|(file, line)| source_href(&l.plugin, file, *line));
                    crate::js::map([
                        ("plugin", Data::String(l.plugin.clone())),
                        ("level", Data::String(level.into())),
                        ("message", Data::String(l.message.clone())),
                        (
                            "file",
                            l.at.as_ref()
                                .map_or(Data::Nil, |(f, _)| Data::String(f.clone())),
                        ),
                        (
                            "line",
                            l.at.as_ref()
                                .map_or(Data::Nil, |(_, n)| Data::Integer(i64::from(*n))),
                        ),
                        ("href", href.map_or(Data::Nil, Data::String)),
                        ("count", Data::Integer(i64::from(l.count))),
                    ])
                })
                .collect(),
        )
    })
}

/// Runs `source` in `script`'s VM under its watchdog: as an expression first (`return (<source>)`),
/// else as a statement block. Call inside the host's execution context if bindings read host state.
pub fn eval_script(script: &Script, source: &str) -> Result<String, String> {
    let f = script
        .with_ctx(|ctx| compile(ctx, source))
        .ok_or_else(|| "the plugin has no VM".to_owned())??;
    script
        .eval_fn_with(&f, |_| [], show)
        .map_err(|e| e.message)
}

/// [`eval_script`] in the VM asking: the console's own plugin, already running.
pub fn eval_here(ctx: &mut HostCtx<'_>, source: &str) -> Result<String, String> {
    let f = compile(ctx, source)?;
    let fn_val = f.val(ctx);
    let val = crate::js::call_fn_val(ctx, fn_val, Val::UNDEFINED, &[]).map_err(|e| e.message)?;
    Ok(show(ctx, val))
}

/// Compiles `source` as an expression (`return (<source>);`) first, else as statements.
pub fn compile(ctx: &mut HostCtx<'_>, source: &str) -> Result<JsFn, String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (ctx, source);
        return Err("console evaluation is disabled in web builds (no runtime JS compiler)".to_owned());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
    let expr = format!("return (function(require) {{ return (function() {{ return ({source}); }}); }});");
    let block = format!("return (function(require) {{ return (function() {{\n{source}\n}}); }});");
    let factory = ctx
        .eval_module(&expr, "=console")
        .or_else(|_| ctx.eval_module(&block, "=console"))
        .map_err(|e| ctx.format_val(e))?;
    let req = ctx.get_global("require").unwrap_or(Val::UNDEFINED);
    let val = crate::js::call_fn_val(ctx, factory, Val::UNDEFINED, &[req])
        .map_err(|e| e.message)?;
    JsFn::pin(ctx, val).ok_or_else(|| "console: compiled snippet was not callable".to_owned())
    }
}

/// Borrows a [`Data`] tree and implements [`serde::Serialize`] directly with the exact same JSON
/// projection as [`Data::to_json`], avoiding an intermediate `serde_json::Value` DOM allocation.
pub struct DataJson<'a>(pub &'a Data);

impl serde::Serialize for DataJson<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeMap as _, SerializeSeq as _};
        match self.0 {
            Data::Nil => serializer.serialize_unit(),
            Data::Bool(b) => serializer.serialize_bool(*b),
            Data::Integer(i) => serializer.serialize_i64(*i),
            Data::Number(n) => match serde_json::Number::from_f64(*n) {
                Some(num) => serde::Serialize::serialize(&num, serializer),
                None => serializer.serialize_unit(),
            },
            Data::String(s) => serializer.serialize_str(s),
            Data::Bytes(b) => serializer.collect_seq(b.iter().copied()),
            Data::List(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(&DataJson(item))?;
                }
                seq.end()
            }
            Data::Map(fields) => {
                let mut map = serializer.serialize_map(Some(fields.len()))?;
                for (k, v) in fields {
                    map.serialize_entry(k, &DataJson(v))?;
                }
                map.end()
            }
        }
    }
}

/// Formats a JS value as the console shows it: plain objects/arrays as JSON, strings quoted.
pub fn show(ctx: &mut HostCtx<'_>, val: Val) -> String {
    if val.is_undefined() {
        return "undefined".to_owned();
    }
    if val.is_null() {
        return "null".to_owned();
    }
    if val.is_str() {
        return format!("{:?}", ctx.as_str(val).unwrap_or_default());
    }
    if let Some(bytes) = ctx.as_bytes(val) {
        return format!("Uint8Array({})", bytes.len());
    }
    if ctx.is_object(val) || ctx.is_array(val) {
        let d = Data::from_val(ctx, val);
        return serde_json::to_string_pretty(&DataJson(&d))
            .unwrap_or_else(|_| ctx.format_val(val));
    }
    ctx.format_val(val)
}

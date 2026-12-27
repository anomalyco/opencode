//! `crates/opencode-plugin-spec/docs/api.md`: the reference manual, for people and models alike.

use super::model::{Contract, Gate, HALVES, Member, MemberKind, TypeDef, TypeKind, context_type};
use super::sig;
use super::{GENERATED, Out};

pub fn api(c: &Contract) -> String {
    let mut o = Out::default();
    o.line(&format!("# OpenCode plugin API reference (contract {})", c.contract));
    o.blank();
    o.line(&format!("> {GENERATED} For a walkthrough, read [Writing a plugin](writing-a-plugin.md)."));
    o.blank();
    o.line("Contents: [Versioning](#versioning) · [Modules and globals](#modules-and-globals) · [Contexts](#contexts) · [Contributions](#contributions) · [Services](#services) · [UI nodes](#ui-nodes) · [Semantic tokens](#semantic-tokens) · [Enums](#enums) · [Types](#types) · [plugin.toml](#plugintoml)");
    o.blank();

    o.line("## Versioning");
    o.blank();
    o.line(&format!("Contract versions are `{}`. This is contract `{}`.", c.versioning.format, c.contract));
    o.blank();
    for r in &c.versioning.rules {
        o.line(&format!("- {r}"));
    }
    o.blank();

    o.line("## Modules and globals");
    o.blank();
    o.line("### `require(\"@opencode/plugin\")`");
    o.blank();
    members(&mut o, &c.plugin_module);
    o.line("### `require(\"@opencode/ui\")`");
    o.blank();
    o.line("Every [UI node](#ui-nodes) constructor, and:");
    o.blank();
    members(&mut o, &c.ui_extras);
    o.line("The `plugins/types/ui.d.ts` declaration file also aliases the `Ui*` types without their prefix (`ui.Node`, `ui.BoxProps`, `ui.Event`). Every contract type is globally visible in `plugins/opencode.d.ts`.");
    o.blank();
    o.line("### `require(\"@rune/signal\")`");
    o.blank();
    o.line("| Member | Type | Description |");
    o.line("|---|---|---|");
    o.line("| `.new` | `<T extends unknown[] = any[]>() => ScriptSignal<T>` | Creates a new plugin-owned script signal. |");
    o.blank();
    for g in &c.globals {
        o.line(&format!("### `{}`", g.name));
        o.blank();
        o.line(&g.doc);
        o.blank();
        if g.kind == MemberKind::Library {
            members(&mut o, &g.members);
        } else {
            o.line(&code(&format!("{}{}", g.name, cell(&sig::ts_type(g.sig.as_deref().unwrap_or("() -> ()"))))));
            o.blank();
        }
    }

    o.line("## Contexts");
    o.blank();
    o.line(&c.context.doc);
    o.blank();
    for half in HALVES {
        o.line(&format!("### `{}`", context_type(half)));
        o.blank();
        o.line("| Member | Type | Description |");
        o.line("|---|---|---|");
        for m in c.context.members.iter().filter(|m| m.halves.iter().any(|h| h == half)) {
            o.line(&format!("| `{}` | {} | {} |", m.name, member_type(m), cell(&m.doc)));
        }
        let services: Vec<String> = c.services_for(half).map(|s| format!("[`{}`](#{})", s.name, Anchor(&s.name))).collect();
        o.line(&format!("| `services` | `{}` | Lazy host services map for destructuring (`const {{ Server, I18n }} = ctx.services`). |", if half == "app" { "AppServices" } else { "WindowServices" }));
        o.line(&format!("| `GetService` | `(name) => <Name>Service` | One of: {}. |", services.join(", ")));
        for k in c.contributions_for(half) {
            o.line(&format!("| `{}` | `(spec: {}) => {}` | {}{} |", k.method, k.spec, k.returns(), cell(&k.doc), gate_note(k.gate())));
        }
        for e in c.events.iter().filter(|e| e.halves.iter().any(|h| h == half)) {
            o.line(&format!("| `{}` | `Signal<{}>` | {} |", e.name, cell(&sig::ts_signal_payload(&e.payload)), cell(&e.doc)));
        }
        o.blank();
    }

    o.line("## Contributions");
    o.blank();
    o.line("Every `Add*` method returns a handle the host withdraws with the plugin half. Callbacks run on the UI thread; render callbacks (`render`, `label`, `show`, `match`) must be synchronous, and event/command handlers may be `async` and `await` Promises.");
    o.blank();
    o.line("| Kind | Method | Halves | Spec | Desktop's name |");
    o.line("|---|---|---|---|---|");
    for k in &c.contributions {
        let official = c.type_def(&k.spec).and_then(|t| t.official.as_deref()).unwrap_or("—");
        o.line(&format!("| `{}` | `{}` | {} | [`{}`](#{}) | {official}{}{} |", k.kind, k.method, k.halves.join(", "), k.spec, Anchor(&k.spec), note(&k.since, &None), gate_note(k.gate())));
    }
    o.blank();

    o.line("## Services");
    o.blank();
    o.line("Get one with `ctx.GetService(\"Name\")` or destructure lazily from `ctx.services` (`const { Server, I18n } = ctx.services`). Methods named `…Async` return a `Promise<T>`: call them with `await` from an async handler, a task or a signal callback, never from a render.");
    o.blank();
    for s in &c.services {
        o.line(&format!("### {}", s.name));
        o.blank();
        o.line(&format!("{} Halves: {}.{}{}", s.doc, s.halves.join(", "), note(&s.since, &None), gate_note(s.gate())));
        o.blank();
        members(&mut o, &s.members);
    }

    o.line("## UI nodes");
    o.blank();
    o.line("`ui.*` constructors build host elements straight into the frame's arena. Wrap subtrees in `view.Memo` so unchanged frames call no JavaScript at all.");
    o.blank();
    o.line("| Constructor | Category | Props | Description |");
    o.line("|---|---|---|---|");
    for n in &c.nodes {
        o.line(&format!("| {} | {} | [`{}`](#{}) | {} |", code(&format!("ui.{}{}", n.name, cell(&sig::ts_type(&n.sig)))), n.category, n.props, Anchor(&n.props), cell(&format!("{}{}", n.doc, note(&n.since, &None)))));
    }
    o.blank();
    o.line("### Native nodes");
    o.blank();
    o.line("Heavy engines stay native in the host. JavaScript plugins compose them as opaque nodes and drive them through services.");
    o.blank();
    o.line("| Node | Engine | Stays native | Moves to JS |");
    o.line("|---|---|---|---|");
    for n in c.nodes.iter().filter(|n| n.native.is_some()) {
        if let Some(native) = &n.native {
            o.line(&format!("| `ui.{}` | {} | {} | {} |", n.name, cell(&native.engine), cell(&native.native), cell(&native.js)));
        }
    }
    o.blank();

    o.line("## Semantic tokens");
    o.blank();
    o.line("A `Color` is one of these tokens, or `ui.hex(\"#RRGGBB\")`. The host resolves tokens for the current theme and color scheme.");
    o.blank();
    o.line("| Token | Group | Meaning |");
    o.line("|---|---|---|");
    for t in &c.tokens {
        let fallback = t.fallback.as_ref().map(|f| format!(" Falls back to `{f}` on older hosts.")).unwrap_or_default();
        o.line(&format!("| `{}` | {} | {}{fallback}{} |", t.name, t.group, cell(&t.doc), note(&t.since, &t.deprecated)));
    }
    o.blank();

    o.line("## Enums");
    o.blank();
    for e in &c.enums {
        o.line(&format!("### {}", e.name));
        o.blank();
        o.line(&e.doc);
        o.blank();
        o.line("| Value | Meaning |");
        o.line("|---|---|");
        for v in &e.values {
            o.line(&format!("| `\"{}\"` | {}{} |", v.value, cell(&v.doc), note(&v.since, &v.deprecated)));
        }
        o.blank();
    }

    o.line("## Types");
    o.blank();
    for t in c.types.iter().filter(|t| t.kind != TypeKind::Tokens) {
        type_section(&mut o, t);
    }

    o.line("## plugin.toml");
    o.blank();
    o.line(&format!("{} Editors validate it with `plugins/plugin.schema.json`: add `#:schema ../plugin.schema.json` as its first line.", c.manifest.doc));
    o.blank();
    o.line("| Key | Type | Required | Description |");
    o.line("|---|---|---|---|");
    for f in &c.manifest.fields {
        manifest_row(&mut o, "", f);
        for sub in &f.fields {
            manifest_row(&mut o, &format!("{}.", f.name), sub);
        }
    }
    o.blank();
    o.finish()
}

fn manifest_row(o: &mut Out, prefix: &str, f: &super::model::ManifestField) {
    let ty = match (&f.enum_name, f.ty.as_str()) {
        (Some(e), "enum[]") => format!("array of [`{e}`](#{})", Anchor(e)),
        (Some(e), _) => format!("[`{e}`](#{})", Anchor(e)),
        (None, t) => format!("`{t}`"),
    };
    let default = f.default.as_ref().map(|d| format!(" Defaults to `\"{d}\"`.")).unwrap_or_default();
    o.line(&format!("| `{prefix}{}` | {ty} | {} | {}{default} |", f.name, if f.required { "yes" } else { "no" }, cell(&f.doc)));
}

fn type_section(o: &mut Out, t: &TypeDef) {
    o.line(&format!("### {}", t.name));
    o.blank();
    let official = t.official.as_ref().map(|n| format!(" Desktop's plugin API calls it `{n}`.")).unwrap_or_default();
    let generics = t.generics.as_ref().map(|g| format!(" Written `{}{}`.", t.name, sig::ts_generics(Some(g), false))).unwrap_or_default();
    o.line(&format!("{}{official}{generics}", t.doc));
    o.blank();
    match t.kind {
        TypeKind::Alias => {
            o.line(&code(&format!("type {} = {}", t.name, sig::ts_type(t.ty.as_deref().unwrap_or("")))));
            o.blank();
        }
        TypeKind::Record => {
            if !t.extends.is_empty() {
                let bases: Vec<String> = t.extends.iter().map(|b| format!("[`{b}`](#{})", Anchor(b))).collect();
                o.line(&format!("Also takes every field of {}.", bases.join(", ")));
                o.blank();
            }
            if t.fields.is_empty() {
                return;
            }
            o.line("| Field | Type | Description |");
            o.line("|---|---|---|");
            for f in &t.fields {
                o.line(&format!("| `{}` | {} | {}{} |", f.name, code(&cell(&sig::ts_type(&f.ty))), cell(&f.doc), note(&f.since, &f.deprecated)));
            }
            o.blank();
        }
        TypeKind::Object => members(o, &t.members),
        TypeKind::Opaque => {
            o.line("Opaque: the host owns it, and JavaScript sees no fields.");
            o.blank();
        }
        TypeKind::Tokens => {}
    }
}

fn members(o: &mut Out, list: &[Member]) {
    o.line("| Member | Type | Description |");
    o.line("|---|---|---|");
    for m in list {
        let yields = if m.yields { " Async (`Promise`)." } else { "" };
        let deprecated = note(&m.since, &m.deprecated);
        o.line(&format!("| `.{}` | {} | {}{yields}{deprecated}{} |", m.name, member_type(m), cell(&m.doc), gate_note(m.gate())));
    }
    o.blank();
}

fn member_type(m: &Member) -> String {
    let generics = sig::ts_generics(m.generics.as_deref(), false);
    match m.kind {
        MemberKind::Field => code(&cell(&sig::ts_type(m.ty.as_deref().unwrap_or("any")))),
        MemberKind::Signal => code(&format!("Signal<{}>", cell(&sig::ts_signal_payload(m.payload.as_deref().unwrap_or("()"))))),
        _ => {
            let rendered = m
                .sig
                .as_deref()
                .and_then(|s| sig::parse_sig(s).ok())
                .map(|s| format!("{generics}({}) => {}", sig::ts_params(&s.params), sig::ts_return(&s.ret, m.yields, false)))
                .unwrap_or_else(|| sig::ts_type(m.sig.as_deref().unwrap_or("() -> ()")));
            code(&cell(&rendered))
        }
    }
}

/// Wraps `s` in a CommonMark inline code span, using a longer backtick fence with padding spaces
/// whenever `s` itself contains backticks (e.g. template literal types like `#\${string}`).
fn code(s: &str) -> String {
    let mut max_run = 0usize;
    let mut cur = 0usize;
    for b in s.bytes() {
        if b == b'`' {
            cur += 1;
            max_run = max_run.max(cur);
        } else {
            cur = 0;
        }
    }
    if max_run == 0 {
        return format!("`{s}`");
    }
    let fence = "`".repeat(max_run + 1);
    format!("{fence} {s} {fence}")
}

/// Human-readable gate badges rendered inline in `docs/api.md`.
fn gate_note(g: Gate<'_>) -> String {
    if g.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    if let Some(cap) = g.capability {
        parts.push(format!("Requires capability: `\"{cap}\"`"));
    }
    match g.tier {
        Some("bundled") => parts.push("Bundled plugins only".to_owned()),
        Some("privileged") => parts.push("Privileged plugins only".to_owned()),
        Some(other) => parts.push(format!("Tier: `{other}`")),
        None => {}
    }
    if !g.channels.is_empty() {
        let list: Vec<String> = g.channels.iter().map(|ch| format!("`{ch}`")).collect();
        parts.push(format!("Channels: {}", list.join(", ")));
    }
    if g.platforms.len() == 1 && g.platforms[0] == "desktop" {
        parts.push("Desktop only".to_owned());
    } else if !g.platforms.is_empty() {
        parts.push(format!("Platforms: {}", g.platforms.join(", ")));
    }
    format!(" {}.", parts.join(". "))
}

/// "Since 1.2." and "Deprecated: …" notes.
fn note(since: &Option<String>, deprecated: &Option<String>) -> String {
    let since = since.as_ref().map(|v| format!(" Since {v}.")).unwrap_or_default();
    let deprecated = deprecated.as_ref().map(|r| format!(" **Deprecated:** {r}")).unwrap_or_default();
    [since.as_str(), deprecated.as_str()].concat()
}

/// Displays a heading name as a lowercase Markdown anchor without allocating for ASCII inputs.
struct Anchor<'a>(&'a str);

impl std::fmt::Display for Anchor<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.is_ascii() {
            let mut buf = [0u8; 64];
            for chunk in self.0.as_bytes().chunks(buf.len()) {
                for (dst, &src) in buf.iter_mut().zip(chunk) {
                    *dst = src.to_ascii_lowercase();
                }
                // All bytes are ASCII, so UTF-8 validation always succeeds.
                if let Ok(s) = std::str::from_utf8(&buf[..chunk.len()]) {
                    f.write_str(s)?;
                }
            }
            Ok(())
        } else {
            f.write_str(&self.0.to_lowercase())
        }
    }
}

/// Text safe inside a Markdown table cell.
fn cell(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.as_bytes().iter().any(|&b| b == b'|' || b == b'\n') {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        match ch {
            '|' => out.push_str("\\|"),
            '\n' => out.push(' '),
            _ => out.push(ch),
        }
    }
    std::borrow::Cow::Owned(out)
}

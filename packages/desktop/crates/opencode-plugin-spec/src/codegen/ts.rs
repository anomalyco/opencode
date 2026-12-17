//! Generates TypeScript authoring declarations for Psychoscript JavaScript plugins:
//! - `plugins/opencode.d.ts` (global ambient contract types, `task`, `require`, and ambient
//!   `@opencode/plugin`, `@opencode/ui`, `@rune/signal` modules)
//! - `plugins/types/ui.d.ts` and `plugins/types/plugin.d.ts` (path-mapped module stubs)
//! - `plugins/tsconfig.json` (`allowJs` editor configuration)

use super::icons::BUILTIN_ICONS;
use super::model::{Contract, Gate, HALVES, Member, MemberKind, TypeDef, TypeKind, context_type};
use super::sig::{self, parse_sig, split_top, unwrap_parens};
use super::{GENERATED, Out};

pub fn definitions(c: &Contract) -> Result<String, String> {
    let mut o = Out::default();
    o.line(&format!("// OpenCode plugin contract {}: TypeScript ambient declarations for Psychoscript JS plugins.", c.contract));
    o.line(&format!("// {GENERATED}"));
    o.line("// Type-check plugins with `tsc --noEmit -p plugins/tsconfig.json`.");
    o.blank();

    o.section("Semantic tokens");
    jsdoc(&mut o, 0, &c.type_def("SemanticToken").map(|t| t.doc.clone()).unwrap_or_default(), None, None);
    o.line("type SemanticToken =");
    for t in &c.tokens {
        let since = t.since.as_ref().map(|v| format!(" Since {v}.")).unwrap_or_default();
        let deprecated = t.deprecated.as_ref().map(|r| format!(" @deprecated {r}")).unwrap_or_default();
        o.line(&format!("    | \"{}\" // {}{since}{deprecated}", t.name, t.doc.replace('\n', " ")));
    }
    o.line(";");
    o.blank();

    o.section("Enums");
    for e in &c.enums {
        jsdoc(&mut o, 0, &e.doc, None, None);
        let mut values: Vec<String> = e.values.iter().map(|v| format!("\"{}\"", v.value)).collect();
        if e.name == "FontWeight" {
            values.push("number".to_owned());
        }
        o.line(&format!("type {} = {};", e.name, values.join(" | ")));
        o.blank();
    }

    o.section("Opaque host types");
    for t in c.types.iter().filter(|t| t.kind == TypeKind::Opaque) {
        jsdoc(&mut o, 0, &t.doc, None, None);
        o.line(&format!("interface {} {{", t.name));
        o.line(&format!("    readonly __opencodeBrand: \"{}\";", t.name));
        o.line("}");
        o.blank();
    }

    o.section("Aliases, records and host objects");
    for t in &c.types {
        match t.kind {
            TypeKind::Alias => {
                if t.name == "IconName" {
                    emit_builtin_icons(&mut o);
                    jsdoc(&mut o, 0, &t.doc, None, None);
                    o.line("type IconName = BuiltinIconName | `file:${string}` | `${string}:${string}` | (string & {});");
                } else {
                    jsdoc(&mut o, 0, &t.doc, None, None);
                    o.line(&format!("type {} = {};", t.name, sig::ts_type(t.ty.as_deref().unwrap_or("any"))));
                }
                o.blank();
            }
            TypeKind::Record => {
                if t.name == "MenuItemSpec" {
                    emit_menu_item_spec(&mut o, c, t);
                } else if t.name == "SlotSpec" {
                    emit_slot_props_map(&mut o, c);
                    emit_slot_spec(&mut o, c, t);
                } else {
                    record(&mut o, c, t);
                }
            }
            TypeKind::Object => {
                let generics = if t.name == "Live" { Some("T = any") } else { t.generics.as_deref() };
                object(&mut o, &t.name, generics, &t.doc, Gate::default(), &t.members)?;
            }
            TypeKind::Tokens | TypeKind::Opaque => {}
        }
    }

    o.section("Services");
    for s in &c.services {
        let halves_note = if s.halves.len() == 2 { "Both halves".to_owned() } else { format!("The {} half only", s.halves.join(", ")) };
        let service_doc = format!("{} {halves_note}: `ctx.GetService(\"{}\")`.", s.doc, s.name);
        object(&mut o, &s.type_name(), None, &service_doc, s.gate(), &s.members)?;
    }

    o.section("Plugin contexts");
    for half in HALVES {
        context(&mut o, c, half)?;
    }

    o.section("Modules");
    jsdoc(&mut o, 0, "`require(\"@opencode/ui\")`: declarative node constructors. Nodes build host elements directly; there is no virtual DOM.", None, None);
    o.line("interface UiLibrary {");
    for n in &c.nodes {
        let native = if n.native.is_some() { " Native: the host renders it." } else { "" };
        jsdoc(&mut o, 1, &format!("{}{native}", n.doc), n.since.as_deref(), None);
        for overload in split_top(&n.sig, '&') {
            let s = parse_sig(unwrap_parens(&overload))?;
            let params = sig::ts_params(&s.params).replace("UiNode[]", "(UiNode | string | number | null | undefined | false)[]");
            o.line(&format!("    {}({params}): {};", n.name, sig::ts_return(&s.ret, false, false)));
        }
    }
    for m in &c.ui_extras {
        member(&mut o, "UiLibrary", m, false)?;
    }
    jsdoc(&mut o, 1, "JSX element factory (`__rune_jsx`): creates a UI node or invokes a function component.", None, None);
    o.line("    h: typeof __rune_jsx;");
    jsdoc(&mut o, 1, "JSX Fragment sentinel (`__rune_frag`, used by `<>...</>`).", None, None);
    o.line("    readonly Fragment: typeof __rune_frag;");
    o.line("}");
    o.blank();

    jsdoc(&mut o, 0, "`require(\"@opencode/plugin\")`: defines a plugin's halves.", None, None);
    o.line("interface PluginLibrary {");
    for m in &c.plugin_module {
        member(&mut o, "PluginLibrary", m, false)?;
    }
    o.line("}");
    o.blank();

    jsdoc(&mut o, 0, "`require(\"@rune/signal\")`: creates plugin-owned script signals.", None, None);
    o.line("interface RuneSignalLibrary {");
    jsdoc(&mut o, 1, "Creates a new plugin-owned script signal.", None, None);
    o.line("    \"new\"<T extends unknown[] = any[]>(): ScriptSignal<T>;");
    o.line("}");
    o.blank();

    o.section("Globals and ambient modules");
    for g in &c.globals {
        match g.kind {
            MemberKind::Library => {
                let lib_name = format!("{}Library", pascal_first(&g.name));
                jsdoc(&mut o, 0, &g.doc, None, None);
                o.line(&format!("interface {lib_name} {{"));
                if g.name == "task" {
                    jsdoc(&mut o, 1, "Per-VM disposal signal, aborted automatically on hot reload or plugin teardown.", None, None);
                    o.line("    readonly signal: AbortSignal;");
                }
                for m in &g.members {
                    member(&mut o, &lib_name, m, false)?;
                }
                o.line("}");
                o.blank();
                jsdoc(&mut o, 0, &g.doc, None, None);
                o.line(&format!("declare const {}: {lib_name};", g.name));
            }
            _ => {
                jsdoc(&mut o, 0, &g.doc, None, None);
                let s = parse_sig(g.sig.as_deref().unwrap_or("() -> ()"))?;
                o.line(&format!("declare function {}({}): {};", g.name, sig::ts_params(&s.params), sig::ts_return(&s.ret, false, false)));
            }
        }
        o.blank();
    }


    o.line("/** Host console logging for plugin scripts. */");
    o.line("declare const console: {");
    o.line("    log(...args: any[]): void;");
    o.line("    info(...args: any[]): void;");
    o.line("    warn(...args: any[]): void;");
    o.line("    error(...args: any[]): void;");
    o.line("    debug(...args: any[]): void;");
    o.line("};");
    o.blank();
    o.line("/** Schedules `callback` after `ms` milliseconds on the host frame clock and returns a timer id. */");
    o.line("declare function setTimeout<A extends unknown[] = []>(callback: (...args: A) => unknown, ms?: number, ...args: A): number;");
    o.line("/** Cancels a timer scheduled by `setTimeout` (or `setInterval`). */");
    o.line("declare function clearTimeout(id?: number | null): void;");
    o.line("/** Schedules `callback` repeatedly every `ms` milliseconds on the host frame clock and returns a timer id. */");
    o.line("declare function setInterval<A extends unknown[] = []>(callback: (...args: A) => unknown, ms?: number, ...args: A): number;");
    o.line("/** Cancels a repeating timer scheduled by `setInterval` (or `setTimeout`). */");
    o.line("declare function clearInterval(id?: number | null): void;");
    o.blank();
    o.line("/** Event delivered to `AbortSignal` listeners when aborted. */");
    o.line("interface AbortEvent {");
    o.line("    readonly type: \"abort\";");
    o.line("    readonly target: AbortSignal;");
    o.line("    readonly currentTarget: AbortSignal;");
    o.line("}");
    o.blank();
    o.line("type AbortListener =");
    o.line("    | ((this: AbortSignal, event: AbortEvent) => unknown)");
    o.line("    | { handleEvent(event: AbortEvent): unknown };");
    o.blank();
    o.line("/** Standard cancellation signal provided by `AbortController`, `AbortSignal.*`, and `task.signal`. */");
    o.line("interface AbortSignal {");
    o.line("    readonly aborted: boolean;");
    o.line("    readonly reason: any;");
    o.line("    onabort: ((this: AbortSignal, event: AbortEvent) => unknown) | null;");
    o.line("    addEventListener(type: \"abort\", listener: AbortListener, options?: { once?: boolean }): void;");
    o.line("    removeEventListener(type: \"abort\", listener: AbortListener): void;");
    o.line("    throwIfAborted(): void;");
    o.line("}");
    o.blank();
    o.line("declare var AbortSignal: {");
    o.line("    readonly prototype: AbortSignal;");
    o.line("    new (): never;");
    o.line("    abort(reason?: any): AbortSignal;");
    o.line("    timeout(milliseconds: number): AbortSignal;");
    o.line("    any(signals: Iterable<AbortSignal>): AbortSignal;");
    o.line("};");
    o.blank();
    o.line("/** Standard controller whose `abort(reason?)` triggers its paired `AbortSignal`. */");
    o.line("interface AbortController {");
    o.line("    readonly signal: AbortSignal;");
    o.line("    abort(reason?: any): void;");
    o.line("}");
    o.blank();
    o.line("declare var AbortController: {");
    o.line("    readonly prototype: AbortController;");
    o.line("    new (): AbortController;");
    o.line("};");
    o.blank();
    o.line("/** JSX Fragment sentinel (`<>...</>`). */");
    o.line("declare const __rune_frag: unique symbol;");
    o.line("/** JSX element factory lowered automatically from `.tsx` and `.jsx` files. */");
    o.line("declare function __rune_jsx(");
    o.line("    tag: string | typeof __rune_frag | ((props: any) => any),");
    o.line("    props?: Record<string, any> | null,");
    o.line("    ...children: any[]");
    o.line("): UiNode;");
    o.blank();
    o.line("/** Ambient JSX type definitions for zero-build `.tsx` and `.jsx` PsychoScript plugins. */");
    o.line("declare namespace JSX {");
    o.line("    type Element = UiNode;");
    o.line("    type ElementType =");
    o.line("        | keyof IntrinsicElements");
    o.line("        | ((props: any) => UiNode | UiNode[] | string | number | boolean | null | undefined);");
    o.line("    interface IntrinsicAttributes {");
    o.line("        key?: string | number;");
    o.line("    }");
    o.line("    interface ElementChildrenAttribute {");
    o.line("        children: {};");
    o.line("    }");
    o.line("    type TextChild = string | number | boolean | null | undefined | TextChild[];");
    o.line("    type RichChild = UiRichItem | boolean | null | undefined | RichChild[];");
    o.line("    type Child = UiNode | string | number | boolean | null | undefined | Child[];");
    o.line("    interface IntrinsicElements {");
    for n in &c.nodes {
        let entry = match n.name.as_str() {
            "icon" => format!("{} & {{ children: IconName }}", n.props),
            "text" | "shimmer" => format!("{} & {{ children?: TextChild }}", n.props),
            "code" => format!(r#"Omit<{}, "content"> & {{ content?: string; children?: TextChild }}"#, n.props),
            "rich" => format!("{} & {{ children?: RichChild }}", n.props),
            _ if n.sig.contains("children:")
                || n.sig.contains("rows:")
                || n.sig.contains("control:")
                || n.sig.contains("fallback:") =>
            {
                format!("{} & {{ children?: Child }}", n.props)
            }
            _ => n.props.clone(),
        };
        o.line(&format!("        {}: {entry};", n.name));
    }
    o.line("    }");
    o.line("}");
    o.blank();
    o.line("/** CommonJS module object for plugin entrypoints and local modules. */");
    o.line("declare var module: { exports: any };");
    o.line("declare var exports: any;");
    o.blank();
    o.line("/** Loads a built-in host module (`@opencode/*`, `@rune/*`) or a local plugin module (`@self/*`, `./...`). */");
    o.line("declare function require(id: \"@opencode/plugin\"): PluginLibrary;");
    o.line("declare function require(id: \"@opencode/ui\"): UiLibrary;");
    o.line("declare function require(id: \"@rune/ui\"): UiLibrary;");
    o.line("declare function require(id: \"@rune/signal\"): RuneSignalLibrary;");
    o.line("declare function require(id: string): any;");
    o.blank();
    o.line("declare module \"@opencode/plugin\" {");
    o.line("    const plugin: PluginLibrary;");
    o.line("    export = plugin;");
    o.line("}");
    o.blank();
    o.line("declare module \"@opencode/ui\" {");
    write_ui_namespace(&mut o, c, 1, false);
    o.line("    const ui: UiLibrary;");
    o.line("    export = ui;");
    o.line("}");
    o.blank();
    o.line("declare module \"@rune/ui\" {");
    write_ui_namespace(&mut o, c, 1, false);
    o.line("    const ui: UiLibrary;");
    o.line("    export = ui;");
    o.line("}");
    o.blank();
    o.line("declare module \"@rune/signal\" {");
    o.line("    const signal: RuneSignalLibrary;");
    o.line("    export = signal;");
    o.line("}");
    o.blank();
    o.line("declare module \"@self/*\" {");
    o.line("    const mod: any;");
    o.line("    export = mod;");
    o.line("}");
    o.blank();

    Ok(o.finish())
}

fn record(o: &mut Out, c: &Contract, t: &TypeDef) {
    let official = t.official.as_ref().map(|n| format!(" Desktop's plugin API calls it `{n}`.")).unwrap_or_default();
    jsdoc(o, 0, &format!("{}{official}", t.doc), None, None);
    let type_params = ts_record_generics(&t.name);
    o.line(&format!("interface {}{type_params} {{", t.name));
    for f in c.fields_of(t) {
        jsdoc(o, 1, &f.doc, f.since.as_deref(), f.deprecated.as_deref());
        let (inner, opt) = sig::strip_optional(&f.ty);
        let q = if opt { "?" } else { "" };
        let ty = ts_record_field_override(&t.name, &f.name)
            .map(str::to_owned)
            .unwrap_or_else(|| sig::ts_type(inner));
        o.line(&format!("    {}{q}: {ty};", f.name));
    }
    o.line("}");
    o.blank();
}

fn object(o: &mut Out, name: &str, generics: Option<&str>, docs: &str, gate: Gate<'_>, members: &[Member]) -> Result<(), String> {
    let type_params = sig::ts_generics(generics, false);
    jsdoc_gated(o, 0, docs, None, None, gate);
    o.line(&format!("interface {name}{type_params} {{"));
    for m in members {
        member(o, name, m, false)?;
    }
    o.line("}");
    o.blank();
    Ok(())
}

fn context(o: &mut Out, c: &Contract, half: &str) -> Result<(), String> {
    let name = context_type(half);
    let services_type = if half == "app" { "AppServices" } else { "WindowServices" };
    let other = if half == "app" { "window" } else { "app" };
    let missing: Vec<&str> = c.services.iter().filter(|s| !s.halves.iter().any(|h| h == half)).map(|s| s.name.as_str()).collect();
    let note = if missing.is_empty() { String::new() } else { format!(" The {other} half alone has: {}.", missing.join(", ")) };
    jsdoc(o, 0, &format!("Lazy host services available in the {half} half (`const {{ Server, I18n }} = ctx.services`).{note}"), None, None);
    o.line(&format!("interface {services_type} {{"));
    for s in c.services_for(half) {
        jsdoc_gated(o, 1, &s.doc, s.since.as_deref(), None, s.gate());
        o.line(&format!("    readonly {}: {};", s.name, s.type_name()));
    }
    o.line("}");
    o.blank();
    let members: Vec<&Member> = c.context.members.iter().filter(|m| m.halves.is_empty() || m.halves.iter().any(|h| h == half)).collect();
    jsdoc(o, 0, &format!("{} The {half} half's: see `plugin.define{}`.", c.context.doc, if half == "app" { "App" } else { "Window" }), None, None);
    o.line(&format!("interface {name}<TOptions = Record<string, unknown>> {{"));
    for m in members {
        member(o, "context", m, m.name == "CreateSignal")?;
    }
    jsdoc(o, 1, &format!("Lazy host services map: destructure services (`const {{ Server, I18n }} = ctx.services`) without eagerly initializing unused ones.{note}"), None, None);
    o.line(&format!("    readonly services: {services_type};"));
    for s in c.services_for(half) {
        jsdoc(o, 1, &format!("Returns a host service by name; each overload narrows the type.{note}"), s.since.as_deref(), None);
        o.line(&format!("    GetService(name: \"{}\"): {};", s.name, s.type_name()));
    }
    for k in c.contributions_for(half) {
        jsdoc_gated(o, 1, &k.doc, k.since.as_deref(), None, k.gate());
        o.line(&format!("    {}", ts_contribution_line(&k.method, &k.spec, k.returns())));
    }
    for e in c.events.iter().filter(|e| e.halves.iter().any(|h| h == half)) {
        jsdoc(o, 1, &e.doc, None, None);
        o.line(&format!("    readonly {}: Signal<{}>;", e.name, sig::ts_signal_payload(&e.payload)));
    }
    o.line("}");
    o.blank();
    Ok(())
}

fn member(o: &mut Out, owner: &str, m: &Member, default_any_pack: bool) -> Result<(), String> {
    let docs = if m.yields { format!("{} Async: returns a Promise (call with `await` from an async handler, task or signal callback).", m.doc) } else { m.doc.clone() };
    jsdoc_gated(o, 1, &docs, m.since.as_deref(), m.deprecated.as_deref(), m.gate());
    if let Some(custom) = ts_member_override(owner, &m.name) {
        o.line(&format!("    {custom}"));
        return Ok(());
    }
    let type_params = sig::ts_generics(m.generics.as_deref(), default_any_pack);
    let line = match m.kind {
        MemberKind::Field => {
            let ty_str = m.ty.as_deref().unwrap_or("any");
            let (inner, opt) = sig::strip_optional(ty_str);
            let q = if opt { "?" } else { "" };
            format!("readonly {}{q}: {};", m.name, sig::ts_type(inner))
        }
        MemberKind::Signal => format!("readonly {}: Signal<{}>;", m.name, sig::ts_signal_payload(m.payload.as_deref().unwrap_or("()"))),
        MemberKind::Method | MemberKind::Function | MemberKind::Library => {
            let s = parse_sig(m.sig.as_deref().unwrap_or("() -> ()"))?;
            let ret = sig::ts_return(&s.ret, m.yields, false);
            format!("{}{type_params}({}): {ret};", m.name, sig::ts_params(&s.params))
        }
    };
    o.line(&format!("    {line}"));
    Ok(())
}

fn jsdoc(o: &mut Out, indent: usize, text: &str, since: Option<&str>, deprecated: Option<&str>) {
    jsdoc_gated(o, indent, text, since, deprecated, Gate::default());
}

fn jsdoc_gated(o: &mut Out, indent: usize, text: &str, since: Option<&str>, deprecated: Option<&str>, gate: Gate<'_>) {
    let pad = "    ".repeat(indent);
    let safe = text.replace("*/", "*\\/");
    let lines: Vec<&str> = safe.lines().collect();
    if lines.len() <= 1 && since.is_none() && deprecated.is_none() && gate.is_empty() {
        let body = lines.first().copied().unwrap_or("");
        o.line(&format!("{pad}/** {body} */"));
        return;
    }
    o.line(&format!("{pad}/**"));
    for l in lines {
        o.line(&format!("{pad} * {l}"));
    }
    if let Some(cap) = gate.capability {
        o.line(&format!("{pad} * @capability {cap}"));
    }
    if let Some(tier) = gate.tier {
        o.line(&format!("{pad} * @tier {tier}"));
    }
    if !gate.channels.is_empty() {
        o.line(&format!("{pad} * @channel {}", gate.channels.join(", ")));
    }
    if !gate.platforms.is_empty() {
        o.line(&format!("{pad} * @platform {}", gate.platforms.join(", ")));
    }
    if let Some(v) = since {
        o.line(&format!("{pad} * @since {v}"));
    }
    if let Some(reason) = deprecated {
        o.line(&format!("{pad} * @deprecated {}", reason.replace("*/", "*\\/")));
    }
    o.line(&format!("{pad} */"));
}

fn ts_record_generics(name: &str) -> &'static str {
    match name {
        "ServerResponse" | "HttpResponse" | "Resource" | "ServerEvent" => "<T = any>",
        "DialogProps" | "DialogSpec" | "PopoverProps" | "PopoverOpenSpec" | "PopoverSpec" => {
            "<TData = Record<string, any>>"
        }
        "McpToolSpec" => "<TArgs = Record<string, any>, TResult = any>",
        _ => "",
    }
}

fn ts_record_field_override(record_name: &str, field_name: &str) -> Option<&'static str> {
    match (record_name, field_name) {
        ("ServerSourceSpec", "connect") => Some("(id: string) => boolean | Promise<boolean>"),
        ("ServerResponse" | "HttpResponse" | "Resource", "json") => Some("T"),
        ("ServerEvent", "data") => Some("T"),
        ("DialogProps" | "PopoverProps" | "PopoverOpenSpec", "data") => Some("TData"),
        ("DialogSpec", "render") => Some("(view: View, props: DialogProps<TData>) => UiNode | null | undefined"),
        ("PopoverSpec", "render") => Some("(view: View, props: PopoverProps<TData>) => UiNode | null | undefined"),
        ("McpToolSpec", "call") => Some("(args: TArgs, context: McpCallContext) => TResult"),
        _ => None,
    }
}

fn ts_member_override(owner: &str, name: &str) -> Option<&'static str> {
    match (owner, name) {
        ("ServerService", "RequestAsync") => Some(
            "RequestAsync<T = any>(method: HttpMethod, path: string, body?: any, options?: ServerRequestOptions): Promise<ServerResponse<T>>;",
        ),
        ("ServerService", "RpcAsync") => Some(
            "RpcAsync<T = any, TInput = any>(rpcId: string, method: string, input?: TInput, options?: ServerRequestOptions): Promise<ServerResponse<T>>;",
        ),
        ("ServerService", "Resource") => Some(
            "Resource<T = any>(path: string, version: MemoVersion, items?: boolean, options?: ServerResourceOptions): Resource<T>;",
        ),
        ("ServerService", "OnEvent") => Some(
            "OnEvent<T = any>(prefix: string, options?: ServerEventOptions): Signal<[ServerEvent<T>]>;",
        ),
        ("HttpService", "FetchAsync") => Some("FetchAsync<T = any>(request: HttpRequest): Promise<HttpResponse<T>>;"),
        ("ContractsService", "Provide") => Some("Provide<T = any>(id: string, value: T): Contribution;"),
        ("ContractsService", "Use") => Some("Use<T = any>(id: string): Live<T>;"),
        ("ContractsService", "Register") => Some("Register<T = any>(registryId: string, item: T): Contribution;"),
        ("ContractsService", "List") => Some("List<T = any>(registryId: string): T[];"),
        ("DialogService", "Open") => Some("Open<TData = Record<string, any>>(id: string, data?: TData): void;"),
        ("PopoverService", "Open") => Some("Open<TData = Record<string, any>>(spec: PopoverOpenSpec<TData>): void;"),
        ("PopoverService", "Toggle") => Some("Toggle<TData = Record<string, any>>(spec: PopoverOpenSpec<TData>): void;"),
        ("PluginLibrary", "defineWindow") => {
            Some("defineWindow<TOptions = Record<string, unknown>>(setup: (ctx: WindowContext<TOptions>) => void): PluginHalf;")
        }
        ("PluginLibrary", "defineApp") => {
            Some("defineApp<TOptions = Record<string, unknown>>(setup: (ctx: AppContext<TOptions>) => void): PluginHalf;")
        }
        ("context", "options") => Some("readonly options: Readonly<TOptions>;"),
        ("context", "BindHotState") => Some("BindHotState<T = any>(save: () => T, load: (state: T) => void): void;"),
        _ => None,
    }
}

fn ts_contribution_line(method: &str, spec: &str, returns: &str) -> String {
    match method {
        "AddSlot" => "AddSlot<K extends SlotName>(spec: SlotSpec<K>): Contribution;".to_owned(),
        "AddDialog" => "AddDialog<TData = Record<string, any>>(spec: DialogSpec<TData>): Contribution;".to_owned(),
        "AddPopover" => "AddPopover<TData = Record<string, any>>(spec: PopoverSpec<TData>): Contribution;".to_owned(),
        "AddMcpTool" => {
            "AddMcpTool<TArgs = Record<string, any>, TResult = any>(spec: McpToolSpec<TArgs, TResult>): Contribution;"
                .to_owned()
        }
        _ => format!("{method}(spec: {spec}): {returns};"),
    }
}

fn emit_builtin_icons(o: &mut Out) {
    jsdoc(o, 0, "Built-in icon names shipped by the host theme and native plugin icons.", None, None);
    o.line("type BuiltinIconName =");
    for name in BUILTIN_ICONS {
        o.line(&format!("    | \"{name}\""));
    }
    o.line(";");
    o.blank();
}

fn emit_slot_props_map(o: &mut Out, c: &Contract) {
    const DEFS: &[(&str, &str)] = &[
        ("WindowEdgeSlotProps", "server?: string; directory?: string; sessionId?: string; width?: number; height?: number;"),
        ("WindowOverlaySlotProps", "server?: string; directory?: string; sessionId?: string; width?: number; height?: number;"),
        ("SessionHeaderSlotProps", "sessionId?: string; directory?: string; server?: string; active?: boolean; compact?: boolean;"),
        ("SessionLocationMenuSlotProps", "sessionId?: string; directory?: string; server?: string; shown?: boolean;"),
        ("SessionPanelEndSlotProps", "sessionId?: string; directory?: string; server?: string; pane?: string;"),
        ("SessionPanelNewSlotProps", "sessionId?: string; directory?: string; server?: string; pane?: string; width?: number; focusToken?: number;"),
        ("HomeSlotProps", "server?: string; directory?: string;"),
        ("DraftSlotProps", "server?: string; directory?: string;"),
        ("MessageFooterSlotProps", "sessionId: string; messageId: string; model?: string; provider?: string; inputTokens: number; outputTokens: number; reasoningTokens: number; cacheReadTokens: number; cacheWriteTokens: number; cost: number; steps: number; completed: boolean;"),
        ("MessageMenuSlotProps", "sessionId: string; messageId: string; role: string; text: string;"),
        ("SidebarSlotProps", "server?: string; directory?: string;"),
    ];
    for (name, body) in DEFS {
        o.line(&format!("interface {name} {{ {body} }}"));
    }
    o.blank();
    jsdoc(o, 0, "Maps each `SlotName` to the narrowed `props` shape passed to `SlotSpec.render`.", None, None);
    o.line("interface SlotPropsMap {");
    if let Some(slots) = c.enum_def("SlotName") {
        for v in &slots.values {
            let mapped = match v.value.as_str() {
                "window.bottom" | "window.right" | "window.top" => "WindowEdgeSlotProps",
                "window.overlay" => "WindowOverlaySlotProps",
                "session.header" => "SessionHeaderSlotProps",
                "session.location.menu" => "SessionLocationMenuSlotProps",
                "session.panel.end" => "SessionPanelEndSlotProps",
                "session.panel.new" | "session.panel.new.list" => "SessionPanelNewSlotProps",
                "home.main" => "HomeSlotProps",
                "new-session.composer.after" => "DraftSlotProps",
                "session.message.footer" => "MessageFooterSlotProps",
                "session.message.menu" => "MessageMenuSlotProps",
                "sidebar.section" | "sidebar.header" | "sidebar.footer" => "SidebarSlotProps",
                _ => "SlotProps",
            };
            o.line(&format!("    \"{}\": {mapped};", v.value));
        }
    }
    o.line("}");
    o.blank();
}

fn emit_slot_spec(o: &mut Out, c: &Contract, t: &TypeDef) {
    let official = t.official.as_ref().map(|n| format!(" Desktop's plugin API calls it `{n}`.")).unwrap_or_default();
    jsdoc(o, 0, &format!("{}{official}", t.doc), None, None);
    o.line("interface SlotSpec<K extends SlotName = SlotName> {");
    for f in c.fields_of(t) {
        jsdoc(o, 1, &f.doc, f.since.as_deref(), f.deprecated.as_deref());
        let (inner, opt) = sig::strip_optional(&f.ty);
        let q = if opt { "?" } else { "" };
        let ty = match f.name.as_str() {
            "at" => "K".to_owned(),
            "render" => "(view: View, props: SlotPropsMap[K]) => UiNode | null | undefined".to_owned(),
            _ => sig::ts_type(inner),
        };
        o.line(&format!("    {}{q}: {ty};", f.name));
    }
    o.line("}");
    o.blank();
}

fn emit_menu_item_spec(o: &mut Out, c: &Contract, t: &TypeDef) {
    o.line("interface MenuItemSpecBase {");
    o.line("    /** Its id within the plugin. */");
    o.line("    id: string;");
    o.line("    /** Its label. */");
    o.line("    title: string;");
    o.line("    /** Ascending order. */");
    o.line("    order?: number;");
    o.line("    /** Optional icon. */");
    o.line("    icon?: IconName;");
    o.line("}");
    o.blank();
    o.line("interface SessionPanelMenuItemSpec extends MenuItemSpecBase {");
    o.line("    menu: \"session.panel\";");
    o.line("    keybind?: string;");
    o.line("    description?: string;");
    o.line("    primary?: boolean;");
    o.line("    when?: (sessionId: string) => boolean | null | undefined;");
    o.line("    opened?: (sessionId: string) => boolean | null | undefined;");
    o.line("    detail?: (sessionId: string) => string | null | undefined;");
    o.line("    enabled?: (sessionId: string) => boolean | null | undefined;");
    o.line("    hover?: (sessionId: string) => void;");
    o.line("    run: (sessionId?: string) => void;");
    o.line("}");
    o.blank();
    o.line("interface ServerAddMenuItemSpec extends MenuItemSpecBase {");
    o.line("    menu: \"server.add\";");
    o.line("    when?: () => boolean | null | undefined;");
    o.line("    enabled?: () => boolean | null | undefined;");
    o.line("    run: () => void;");
    o.line("}");
    o.blank();
    o.line("interface ServerRowMenuItemSpec extends MenuItemSpecBase {");
    o.line("    menu: \"server.row\";");
    o.line("    when?: (serverKey: string) => boolean | null | undefined;");
    o.line("    enabled?: (serverKey: string) => boolean | null | undefined;");
    o.line("    run: (serverKey: string) => void;");
    o.line("}");
    o.blank();
    o.line("interface SessionMessageMenuItemSpec extends MenuItemSpecBase {");
    o.line("    menu: \"session.message\";");
    o.line("    when?: (messageId: string, context?: MessageMenuContext) => boolean | null | undefined;");
    o.line("    enabled?: (messageId: string, context?: MessageMenuContext) => boolean | null | undefined;");
    o.line("    run: (messageId: string, context?: MessageMenuContext) => void;");
    o.line("}");
    o.blank();
    let known = ["session.panel", "server.add", "server.row", "session.message"];
    let has_extra = c
        .enum_def("MenuName")
        .is_some_and(|e| e.values.iter().any(|v| !known.contains(&v.value.as_str())));
    let mut branches = vec![
        "SessionPanelMenuItemSpec",
        "ServerAddMenuItemSpec",
        "ServerRowMenuItemSpec",
        "SessionMessageMenuItemSpec",
    ];
    if has_extra {
        o.line("interface GenericMenuItemSpec extends MenuItemSpecBase {");
        o.line("    menu: Exclude<MenuName, \"session.panel\" | \"server.add\" | \"server.row\" | \"session.message\">;");
        o.line("    description?: string;");
        o.line("    detail?: string | ((target: string) => string | null | undefined);");
        o.line("    when?: (target: string, context?: MessageMenuContext) => boolean | null | undefined;");
        o.line("    enabled?: (target: string, context?: MessageMenuContext) => boolean | null | undefined;");
        o.line("    run: (target?: string, context?: MessageMenuContext) => void;");
        o.line("}");
        o.blank();
        branches.push("GenericMenuItemSpec");
    }
    let official = t.official.as_ref().map(|n| format!(" Desktop's plugin API calls it `{n}`.")).unwrap_or_default();
    jsdoc(o, 0, &format!("{}{official}", t.doc), None, None);
    o.line(&format!("type MenuItemSpec = {};", branches.join(" | ")));
    o.blank();
}

fn pascal_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

fn write_ui_namespace(o: &mut Out, c: &Contract, indent: usize, declare_kw: bool) {
    let pad = "    ".repeat(indent);
    let inner = "    ".repeat(indent + 1);
    let prefix = if declare_kw { "declare " } else { "" };
    o.line(&format!("{pad}{prefix}namespace ui {{"));
    o.line(&format!("{inner}type Token = SemanticToken;"));
    o.line(&format!("{inner}type Color = SemanticToken | HexColor;"));
    for name in c.types.iter().map(|t| &t.name).chain(c.enums.iter().map(|e| &e.name)) {
        if let Some(short) = name.strip_prefix("Ui").filter(|s| !s.is_empty()) {
            o.line(&format!("{inner}type {short} = {name};"));
        }
    }
    o.line(&format!("{pad}}}"));
}

/// `plugins/types/ui.d.ts`: re-exports the `Ui*` types without their prefix (`ui.Node`).
pub fn ui_stub(c: &Contract) -> String {
    let mut o = stub_head("@opencode/ui");
    write_ui_namespace(&mut o, c, 0, true);
    o.blank();
    o.line("declare const ui: UiLibrary;");
    o.line("export = ui;");
    o.finish()
}

/// `plugins/types/plugin.d.ts`.
pub fn plugin_stub() -> String {
    let mut o = stub_head("@opencode/plugin");
    o.line("declare const plugin: PluginLibrary;");
    o.line("export = plugin;");
    o.finish()
}

fn stub_head(module: &str) -> Out {
    let mut o = Out::default();
    o.line(&format!("// {GENERATED}"));
    o.line(&format!("// The host provides `{module}`; this file gives TypeScript and VS Code its types."));
    o.line("// Contract types are ambient globals (see ../opencode.d.ts).");
    o.blank();
    o
}

/// `plugins/tsconfig.json`: VS Code / `tsc` configuration for authoring JavaScript plugins.
pub fn tsconfig() -> String {
    r#"{
  "compilerOptions": {
    "target": "ES2022",
    "module": "Preserve",
    "moduleResolution": "Bundler",
    "jsx": "react",
    "jsxFactory": "__rune_jsx",
    "jsxFragmentFactory": "__rune_frag",
    "allowJs": true,
    "checkJs": false,
    "noEmit": true,
    "strict": false,
    "lib": ["ES2022"],
    "types": []
  },
  "include": [
    "opencode.d.ts",
    "types/**/*.d.ts",
    "*/*.js",
    "*/*/*.js",
    "*/*.jsx",
    "*/*/*.jsx",
    "*/*.ts",
    "*/*/*.ts",
    "*/*.tsx",
    "*/*/*.tsx"
  ]
}
"#
    .to_owned()
}

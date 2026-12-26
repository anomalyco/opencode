//! TypeScript-only generic defaults, `SlotPropsMap`, discriminated `MenuItemSpec`, and
//! `BuiltinIconName` emitters split out of `codegen/ts.rs`.

use super::jsdoc;
use crate::codegen::{GENERATED, Out};
use crate::codegen::icons::BUILTIN_ICONS;
use crate::codegen::model::{Contract, TypeDef};
use crate::codegen::sig;

pub(super) fn ts_record_generics(name: &str) -> &'static str {
    match name {
        "ServerResponse" | "HttpResponse" | "Resource" | "ServerEvent" => "<T = any>",
        "DialogProps" | "DialogSpec" | "PopoverProps" | "PopoverOpenSpec" | "PopoverSpec" => {
            "<TData = Record<string, any>>"
        }
        "McpToolSpec" => "<TArgs = Record<string, any>, TResult = any>",
        _ => "",
    }
}

pub(super) fn ts_record_field_override(record_name: &str, field_name: &str) -> Option<&'static str> {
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

pub(super) fn ts_member_override(owner: &str, name: &str) -> Option<&'static str> {
    match (owner, name) {
        ("ServerService", "RequestAsync") => Some(
            "RequestAsync<T = any>(method: HttpMethod, path: string, body?: any, options?: ServerRequestOptions): Promise<ServerResponse<T>>;",
        ),
        ("ServerService", "RpcAsync") => Some(
            "RpcAsync<T = any, TInput = any>(rpcId: string, method: string, input?: TInput, options?: ServerRequestOptions): Promise<ServerResponse<T>>;",
        ),
        ("ServerService", "Resource") => Some(
            "Resource<T = any>(path: string, version: MemoVersion, items?: boolean, options?: ServerResourceOptions): Resource<T>;\n    Resource<T = any>(path: string, version: MemoVersion, options?: ServerResourceOptions): Resource<T>;",
        ),
        ("ServerService", "OnEvent") => Some(
            "OnEvent<T = any>(prefix: string, options?: ServerEventOptions): Signal<[ServerEvent<T>]>;",
        ),
        ("HttpService", "FetchAsync") => Some("FetchAsync<T = any>(request: HttpRequest): Promise<HttpResponse<T>>;"),
        ("ContractsService", "Provide") => Some("Provide<T = any>(id: string, value: T): Contribution;"),
        ("ContractsService", "Use") => Some("Use(id: \"browser\"): Live<BrowserContract>;\n    Use<T = any>(id: string): Live<T>;"),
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

pub(super) fn ts_contribution_line(method: &str, spec: &str, returns: &str) -> String {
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

pub(super) fn emit_builtin_icons(o: &mut Out) {
    jsdoc(o, 0, "Built-in icon names shipped by the host theme and native plugin icons.", None, None);
    o.line("type BuiltinIconName =");
    for name in BUILTIN_ICONS {
        o.line(&format!("    | \"{name}\""));
    }
    o.line(";");
    o.blank();
}

pub(super) fn emit_slot_props_map(o: &mut Out, c: &Contract) {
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
        ("ComposerBeforeSlotProps", "server?: string; directory?: string; sessionId?: string; draft: boolean;"),
        ("ComposerToolbarSlotProps", "server?: string; directory?: string; sessionId?: string; compact: boolean;"),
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
                "window.bottom" | "window.left" | "window.right" | "window.top" => "WindowEdgeSlotProps",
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
                "composer.before" => "ComposerBeforeSlotProps",
                "composer.toolbar" => "ComposerToolbarSlotProps",
                "titlebar.end" => "WindowEdgeSlotProps",
                _ => "SlotProps",
            };
            o.line(&format!("    \"{}\": {mapped};", v.value));
        }
    }
    o.line("}");
    o.blank();
}

pub(super) fn emit_slot_spec(o: &mut Out, c: &Contract, t: &TypeDef) {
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

pub(super) fn emit_menu_item_spec(o: &mut Out, c: &Contract, t: &TypeDef) {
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
    o.line("interface SessionRowMenuItemSpec extends MenuItemSpecBase {");
    o.line("    menu: \"session.row\";");
    o.line("    when?: (sessionId: string) => boolean | null | undefined;");
    o.line("    enabled?: (sessionId: string) => boolean | null | undefined;");
    o.line("    run: (sessionId: string) => void;");
    o.line("}");
    o.blank();
    o.line("interface ComposerAddMenuItemSpec extends MenuItemSpecBase {");
    o.line("    menu: \"composer.add\";");
    o.line("    when?: () => boolean | null | undefined;");
    o.line("    enabled?: () => boolean | null | undefined;");
    o.line("    run: () => void;");
    o.line("}");
    o.blank();
    let known = ["session.panel", "server.add", "server.row", "session.message", "session.row", "composer.add"];
    let has_extra = c
        .enum_def("MenuName")
        .is_some_and(|e| e.values.iter().any(|v| !known.contains(&v.value.as_str())));
    let mut branches = vec![
        "SessionPanelMenuItemSpec",
        "ServerAddMenuItemSpec",
        "ServerRowMenuItemSpec",
        "SessionMessageMenuItemSpec",
        "SessionRowMenuItemSpec",
        "ComposerAddMenuItemSpec",
    ];
    if has_extra {
        o.line("interface GenericMenuItemSpec extends MenuItemSpecBase {");
        o.line("    menu: Exclude<MenuName, \"session.panel\" | \"server.add\" | \"server.row\" | \"session.message\" | \"session.row\" | \"composer.add\">;");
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

pub(super) fn pascal_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

pub(super) fn write_ui_namespace(o: &mut Out, c: &Contract, indent: usize, declare_kw: bool) {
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
    "types": [],
    "paths": {
      "@opencode/plugin": ["./types/plugin.d.ts"],
      "@opencode/ui": ["./types/ui.d.ts"],
      "@rune/ui": ["./types/ui.d.ts"]
    }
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

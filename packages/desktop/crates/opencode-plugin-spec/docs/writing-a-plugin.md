# Writing a plugin

An OpenCode plugin is a folder of CommonJS JavaScript (Psychoscript) source and a `plugin.toml`. There is nothing to compile: the app loads the source directly, and saving a file reloads the plugin in place. The full API is in the [reference](api.md); every name below links into it.

```mermaid
flowchart LR
  subgraph Folder["plugins/&lt;id&gt;/"]
    TOML["plugin.toml"]
    WIN["init.js<br/>window half"]
    APP["app.js<br/>app half (optional)"]
    MOD["*.js<br/>local modules"]
  end
  WIN -->|"ctx.Add*"| HOST["Host: contributions,<br/>services, native nodes"]
  APP -->|"ctx.Add*"| HOST
  WIN <-->|"Contracts.Provide / Use"| APP
  WIN -->|"require('./…')"| MOD
```

## 1. Lay out the folder

```text
plugins/session-stats/
  plugin.toml
  init.js
  format.js
```

```toml
#:schema ../plugin.schema.json
id = "session-stats"
name = "Session stats"
version = "1.0.0"
contract = "1.22"
description = "A session's tokens, spend and last 20 tool calls"

[[stores]]
name = "show-spend"
```

- `contract` names the [contract version](api.md#versioning) the plugin targets. Any 1.x host runs a 1.0 plugin.
- `entry` defaults to `init.js`, the window half. Add `app = "app.js"` for an app half.
- `capabilities` lists the privileged [capabilities](api.md#capability) the plugin needs (for example `capabilities = ["network", "workspace-write"]`). Third-party installed and package plugins are default-deny: any undeclared privileged API call fails closed.
- `ctx.options` exposes a frozen read-only object with the user's configured options for the plugin from `opencode.json` (or `{}` when unset).
- The `#:schema` line gives TOML editors completion and checks from [`plugin.schema.json`](../../../plugins/plugin.schema.json).

## 2. Define a half

```js
const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");

module.exports = plugin.defineWindow((ctx) => {
    const Layout = ctx.GetService("Layout");

    ctx.AddCommand({
        id: "open",
        title: "Session stats: Toggle panel",
        bind: "mod+shift+s",
        slash: { name: "stats" },
        run: () => {
            Layout.TogglePanel("main");
        },
    });

    ctx.AddPanel({
        id: "main",
        title: "Session stats",
        render: (view, props) => {
            return ui.text(`Session ${props.sessionId}`, { color: "text-weak" });
        },
    });
});
```

| Half | Defined with | Runs | Use it for |
|---|---|---|---|
| Window | [`plugin.defineWindow`](api.md#requireopencodeplugin) in `init.js` | Once per window | UI: panels, pills, dialogs, commands |
| App | [`plugin.defineApp`](api.md#requireopencodeplugin) in `app.js` | Once per process | Processes, server sources, menu bar items, shared state |

- `ctx.GetService("Name")` returns a typed [service](api.md#services). A typo in the name is a TypeScript type error under `plugins/tsconfig.json`.
- Each `ctx.Add*` call adds a [contribution](api.md#contributions). The host withdraws it when the half goes away.
- The halves share values through [`Contracts`](api.md#contracts): `Contracts.Provide("my-plugin", api)` in one, `Contracts.Use("my-plugin")` in the other.

### Porting an Electron GUI plugin

The Electron client loaded a plugin's `./gui-experimental` export as a CommonJS bundle. Desktop loads a Psychoscript folder from that same export. Point it at the folder's `plugin.toml` (the resolved file has to have that name) and put `init.js` beside it:

```json
{
  "exports": {
    "./gui-experimental": "./gui/plugin.toml"
  }
}
```

When that package is an active plugin on the local server, the native desktop app loads the folder. A server entry in the same package stays the server plugin. The server skips a `.js` or `.cjs` file at that export, which is the old Electron bundle. To run the folder by itself, pass it to `opencode-desktop --plugin-dir`, or install it under `<data>/plugins/<id>/`. See [Run and install it](#8-run-and-install-it).

For example, put this in `init.js` next to the `plugin.toml` from step 1. In a session, choosing `/plugin-check` or clicking the Check plugin pill shows the same toast.

```js
const plugin = require("@opencode/plugin");

module.exports = plugin.defineWindow((ctx) => {
    const Toast = ctx.GetService("Toast");
    function check() {
        Toast.Info("The plugin is running");
    }

    ctx.AddCommand({
        id: "check",
        title: "Check plugin",
        slash: { name: "plugin-check" },
        run: check,
    });
    ctx.AddComposerPill({
        id: "check",
        show: () => ({ label: "Check plugin" }),
        run: check,
    });
});
```

To read or replace the open draft, use [`Composer`](api.md#composer). `Text()` reads it, `SetText(text)` replaces it, `InsertText(text)` inserts at the caret, and `Focus()` moves the keyboard into the composer. Those four are in the contract since 1.14, so the `contract = "1.15"` manifest from step 1 can call them. To open another draft with text already typed in, call [`Layout.NewDraft(directory, prompt)`](api.md#layout). [`Composer.Directory()`](api.md#composer) is the active session's or draft's workspace folder.

## 3. Build UI with `ui.*`

```js
render: (view, props) => {
    return view.Memo("panel", `${props.sessionId}:${changed.Version()}`, () =>
        ui.col({ w: "full", pad: 16, gap: 12, fill: "bg-base" }, [
            ui.text("Context tokens", { size: 12, color: "text-weak" }),
            ui.metric({ value: total, text: format.int(total), weight: "semibold" }),
            ui.button({
                text: "Compact",
                size: "small",
                onPress: view.Handler(() => {
                    // Mutating host commands (session.compact/undo/redo, prompt.stop)
                    // require capabilities = ["server-write"] on user/package plugins.
                    Commands.Run("session.compact");
                }),
            }),
        ])
    );
},
```

- Nodes are declarative: build the tree you want, return it, and never mutate it.
- Wrap each render in [`view.Memo`](api.md#view) with a version that changes only when the output should. An unchanged frame then runs no JavaScript at all.
- Colors are [semantic tokens](api.md#semantic-tokens) such as `"surface-1"` or `"status-danger"`. They follow the theme. Use `ui.hex("#RRGGBB")` only for a literal color.
- Borders on `ui.box`, `ui.row`, and `ui.col` paint over the fill without taking layout space. Use [`ui.frame`](api.md#uiframeprops) when a container's border (or `borderSides`) should take room in layout, snapped to device pixels at every display scale as a CSS `border-box` border does.
- Long lists go in [`ui.virtualList`](api.md#uivirtuallistprops), which uses 0-based indices (`0..count - 1`) and builds only the rows on screen.
- Heavy views are [native nodes](api.md#native-nodes): `ui.terminalSurface`, `ui.browserSurface`, `ui.codeView`, `ui.diffView`, `ui.fileTree`, `ui.markdown` and `ui.genUi`. Get their handles from a service, such as `Terminal.Create` or `Workspace.OpenDocument`.

## 4. React to events and do async work

**Request a redraw when what you draw changes.** A render can read a local variable, but the host cannot observe writes to it. After changing a value used by a panel, label, badge, menu, or command's `enabled` or `hidden` callback, fire a signal created with `ctx.CreateSignal()` or call `.Refresh()` on the contribution. Include the signal's `.Version()` in any `view.Memo` that reads the value. Update the value *before* notifying the host. Do not request a redraw for a retry deadline, a cache fill that nobody displays, or a duplicate answer.

```js
const changed = ctx.CreateSignal();
let title = "";
function setTitle(nextTitle) {
    if (title === nextTitle) return;
    title = nextTitle;
    changed.Fire();
}
```

Reactive service reads keep their own invalidation: for example, a render that reads `Terminal.List` can follow a host-side title change. If you *copy* the title into plugin state and draw that copy instead, notify on changes to the copy.

```js
const Server = ctx.GetService("Server");
const changed = ctx.CreateSignal();

Server.OnEvent("session.updated").Connect((event) => {
    changed.Fire(); // redraws, and bumps changed.Version()
});

function refresh(sessionId) {
    task.spawn(async () => {
        const res = await Server.RequestAsync("GET", `/api/session/${sessionId}`);
        if (res.ok) {
            changed.Fire();
        }
    });
}
```

```mermaid
sequenceDiagram
  participant H as Async handler or task
  participant S as Host service
  participant W as Worker thread
  H->>S: await Server.RequestAsync(...)
  S->>W: send off the UI thread
  Note over H: Promise pending, the frame goes on
  W-->>S: response
  S-->>H: resolve with ServerResponse
  H->>H: changed.Fire() redraws
```

- Every event source is a [`Signal`](api.md#signal): `.Connect`, `.Once` and `.Wait` (returns a `Promise`). Connections end with the half.
- Methods named `…Async` return a `Promise<T>`. Call them with `await` from an `async` handler, a signal callback or a [`task`](api.md#task) function.
- Render callbacks (`render`, `label`, `show`, `match`) must be synchronous. Read cached data there, such as [`Server.Resource`](api.md#server).
- `task.delay` and `await task.wait` cost no CPU while they wait.

## 5. Keep state

| State | Use |
|---|---|
| Saved with the app, shared by every window | [`Store.Value`](api.md#store) and `Store.SessionValue`; declare the names under `[[stores]]` |
| Text the user types | [`ctx.CreateEditor`](api.md#windowcontext) with `ui.field`; text, caret and undo survive a reload |
| Plain JS objects | Locals in the setup function; `ctx.BindHotState` carries them across a hot reload |

## 6. Speak the user's language

Put a catalog per language in `locales/<id>.json`, flat objects of message keys in the app's format: `{{name}}` placeholders, and plural forms as `key.one`, `key.other` (CLDR categories).

```json
{ "stats.title": "Session stats", "calls.one": "{{count}} tool call", "calls.other": "{{count}} tool calls" }
```

```js
const I18n = ctx.GetService("I18n");
ui.text(I18n.T("stats.title"));
ui.text(I18n.T("calls", { count: calls.length }));
ui.text(I18n.Number(cost, { style: "currency" }));
ui.text(I18n.Date(session.created, "dateTime"));
```

- [`I18n.T`](api.md#i18n) looks up the plugin's `locales/<lang>.json`, falls back to `locales/en.json`, then to the host's own message catalog (singular and plural keys), and finally to the key itself. With a number `count`, it picks the plural form the language uses. Built-in plugins whose copy already lives in the host catalog do not need to duplicate `locales/*.json` files.
- `Number`, `Date`, `RelativeTime`, `RelativeDay` and `List` write values as the app writes them in the interface language. For currency amounts that should follow the locale's full currency pattern (such as `1.234,50 $` or `1,84 USD`) rather than a compact `$` prefix, pass `localePattern: true` to `I18n.Number`.
- `I18n.Direction()` says whether the language reads right to left. Everything drawn redraws when the language changes; connect `I18n.Changed` for state you keep.

## 7. Check it

Run these from the repository root:

```sh
tsc --noEmit -p plugins/tsconfig.json
scripts/guardrails.sh
```

- `plugins/tsconfig.json` enables `allowJs` and `checkJs` against `plugins/opencode.d.ts` and `plugins/types/*.d.ts`, giving VS Code and `tsc` full IntelliSense and type checking on plain `.js` plugin files.
- **CommonJS modules only:** Psychoscript uses `require("./foo")` / `require("@self/foo")` and `module.exports = ...`. Do not use ES module `import` / `export` syntax; `scripts/guardrails/arch-check.mjs` rejects it on built-in plugins.
- **JSDoc types:** Add `/** @type {DiffMode} */` or `/** @param {PanelProps} props */` whenever you want stricter checking in a `.js` file.

## 8. Run and install it

A plugin is its folder and nothing else: `plugin.toml`, `*.js`/`*.jsx`/`*.ts`/`*.tsx`, `*.json`, `*.html`, `*.css`, `*.wgsl`, and `icons/**/*.svg` (up to depth 3). The app reads no other file in it, and never loads native code from it.

| Where | How it runs |
|---|---|
| `opencode-desktop --plugin-dir <folder>` | A plugin folder, or a folder of them, for this launch. It runs without asking. |
| `<data>/plugins/<id>/` | Installed for every launch. The first run asks. It can't take a built-in's id. |
| `<config>/plugins-override/<id>/` | Replaces the built-in with the same id. The first run asks. |

`<data>` and `<config>` are `%APPDATA%\rune-opencode` on Windows and `~/Library/Application Support/rune-opencode` on macOS; Linux follows XDG.

- **Trust & capabilities.** Third-party installed and package plugins are default-deny and only receive the privileged capabilities declared in `plugin.toml` (`capabilities = [...]`); built-in admin APIs (`Updater`, `Plugins.UpdateAsync`, `Plugins.CheckUpdatesAsync`) stay reserved for built-in plugins. Before an installed, package, or overriding plugin first runs, the app asks *Enable plugin "<name>"?* and lists its source provenance and exact requested capabilities. The answer holds for the plugin's files as they are: the app remembers their SHA-256, and a changed file asks again, also when you reload the plugin after editing it. The plugin runs once the answer is saved, so a crash can't run it under an OK the app then forgets. *Not now* asks again on the next launch. Turning the plugin off in Settings forgets the OK: turning it on asks again.
- **Reload.** Saving a file reloads the plugin in place in a development build, or in any build started with `--plugin-hot`. Settings › Extensions › Plugins also has Reload, and a switch that turns the plugin off.
- **Inspect.** `opencode-desktop --plugin-index` prints every plugin, where it runs from, its state and what it contributed.

## 9. Zero-build TypeScript, JSX, and bundling

OpenCode Desktop compiles `.ts`, `.jsx`, and `.tsx` entry files (`entry` / `app` in `plugin.toml`) and sibling modules directly on load using its embedded transformer, with no external build step required during development:

- **Desktop (`.js`, `.jsx`, `.ts`, `.tsx`):** Plain `.js` files use CommonJS (`require` / `module.exports`). `.ts` and `.tsx` files may use ESM `import` / `export default` (transpiled to the host module loader) or CommonJS; `.tsx` lowers JSX via `__rune_jsx` / `__rune_frag`. Built-in repository plugins under `packages/desktop/plugins/` stay on CommonJS `.js` (enforced by `arch-check.mjs`).
- **Web (`wasm32`):** The browser build ships the bytecode runtime only and executes precompiled built-in `.psbc` bundles (it does not embed the compiler or load third-party folders).
- **Bundle checklist (when using `esbuild` for third-party npm packages):**
  ```sh
  esbuild src/gui.ts --bundle --format=cjs --target=es2021 \
    --external:@opencode/* --external:@rune/* --outfile=gui/init.js
  ```
  - Keep every file under **2 MiB**.
  - Target **ES2021** (do not emit `#private` class fields or `static {}` blocks).
  - Do not pass circular objects across host boundaries or `Data` payloads.
  - Avoid `Symbol()` keys, `Proxy`, and ES5-downleveled `new fn()` helper classes (use ES2015+ `class` syntax).
  - Keep `@opencode/plugin`, `@opencode/ui`, and `@rune/ui` external.

## 10. Surfaces, services, and widgets

### Slots (19 `SlotName` targets)

`window.top`, `window.bottom`, `window.right`, `window.overlay`, `titlebar.end`, `sidebar.header`, `sidebar.section`, `sidebar.footer`, `home.main`, `new-session.composer.after`, `session.header`, `session.location.menu`, `session.panel.end`, `session.panel.new`, `session.panel.new.list`, `session.message.footer`, `session.message.menu`, `composer.before`, and `composer.toolbar`.

Set `alwaysInTitlebar: true` on `TitlebarItemSpec` to keep a titlebar button in the top bar across both Top-Tabs and Side-Tabs layouts (otherwise it moves into the sidebar footer in Side-Tabs).

### Menus (6 `MenuName` targets)

`session.panel`, `session.row`, `session.message`, `composer.add`, `server.add`, and `server.row`.

`Menu.OpenAsync` accepts `icon`, `shortcut` (keycap chips; alias taking precedence over `keys`), `keybind`, `detail`, `checked`, `danger`, `enabled`, and nested `children` submenus.

### Capabilities (14 `Capability` flags)

`process`, `network`, `workspace-write`, `terminal`, `server-write`, `server-rpc` (implied by `server-write`), `servers`, `secrets`, `embeds`, `windows`, `microphone`, `clipboard-read`, `power`, and `shaders` (high-impact: slow or infinite fragment loops can stall or reset the GPU driver).

### Services and helpers

| Area | APIs and behavior |
| --- | --- |
| In-memory store | `Store.Memory` holds reactive values in the window half with no disk write or `[[stores]]` entry. |
| Contracts and registries | `Contracts.Use("browser")` returns the desktop `BrowserContract` (`embeds`). `Contracts.Register`, `List`, and `RegistryChanged` store copy-isolated N-to-1 entries (window-half entries stay scoped to one window; app-half entries are visible everywhere). |
| Confined data files | `App.ReadDataFileAsync`, `ReadDataBytesAsync`, `WriteDataFileAsync`, `ListDataDirAsync`, and `DeleteDataFileAsync` stay inside `PluginDataDir` (or `TempDir` with `{ temp: true }`) with no extra capability, serialized under a shared 64 MiB quota. |
| Remote workspace reads | On remote servers and `wasm32`, `Workspace` reads fall back to `/api/fs/*`, reporting `0` for `size` and `modified`. |
| Binary processes and audio | `Process` supports `{ encoding: "bytes" }`, `WriteBytes`, `OutputBytes`, and `stdoutBytes`/`stderrBytes`. `Audio.SetVolume` clamps gain to `0..1` on the plugin's active clip. |
| Surfaces, clipboard, windows | `Images.UpdateEncodedAsync` decodes PNG/JPEG/WebP off the UI thread; `Images.UpdateRgbaRect` patches a rect and resubmits the full frame (returns `false` when readback is unavailable). `System.ClipboardTextAsync` needs `clipboard-read`. `Windows.Displays` and `ParentBounds` return geometry. `Server.OnEvent(type, { allServers: true })` includes `event.server`. |
| Theme, route, ownership | `Theme.Scheme`/`SetScheme`, `App.Route`/`RouteChanged`, and `Sessions.SetOwner` (`hideFromList` and `badge` are rendered; `icon` is stored for later; entries reap on stop or reload). |
| Composer, editors, mentions | `Composer.IsEmpty`, `Directory`, `Agent`, `SetAgent`, `Selection`, `SetSelection`, `RevealCaret`, and `Submitted`. `Editor.SelectionUtf16`/`SetSelectionUtf16` pair with the UTF-8 methods. `ctx.AddMentionProvider` is synchronous (32-item aggregate cap, 500 ms inter-callback budget, 500 ms context-keyed TTL cache). |

### 2D vector canvas (`ui.canvas`)

`ui.canvas` draws directly in Rune's GPU uber-quad pass with zero offscreen bitmap allocation on native desktop and `wasm32`. Caps: **2,048** shapes, **16,384**-unit estimated complexity budget (`path` costs `max(8, d.len / 8)`, `arc` costs `32`), **32 KiB** per SVG `d` string, and **32** dash or gradient-stop entries.

```js
ui.canvas({
    w: 120,
    h: 120,
    viewBox: [100, 100],
    shapes: [
        { kind: "circle", center: [50, 50], radius: 40, stroke: "border-weak", strokeWidth: 8 },
        { kind: "arc", center: [50, 50], radius: 40, startAngle: -1.57, endAngle: 2.1, stroke: "status-success", strokeWidth: 8, cap: "round" },
        { kind: "path", d: "M 34 52 L 45 63 L 66 39", stroke: "text-strong", strokeWidth: 5, cap: "round" },
    ],
    onPointerDown: view.Handler((ev) => console.log(ev.nx, ev.ny)),
}, [
    ui.text("78%", { size: 18, weight: "semibold" }),
]);
```

### Widgets and interaction upgrades

- **7 new nodes:** `ui.progressBar` (determinate or 30 fps `indeterminate` sweep), `ui.tabs` (`pill` or `underline`, optional icon/badge/disabled), `ui.collapsible`, `ui.slider` (with optional `showValue`; `onChange` delivers `{ numberValue, committed }`), `ui.table` (controlled: caller-owned sorting, capped at 64 columns / 2,000 rows, optional opaque `stickyHeader`, `onSort`, `onRowPress`), `ui.tree` (depth 32 / 2,000 visible nodes, `onSelect`, `onToggle`), and `ui.chart` (`line`, single-series `bar` plotting `series[0]`, or `sparkline`; `onHover` fires for `line` and `bar` only).
- **Upgrades:** `ui.segmented` adds `showLabels` (with optional item `icon`); `ui.badge` supports `variant`, `icon`, `mono`, `standard`, and `highContrast`; `ui.icon` adds `spin` and `essential` (30 fps rotation respecting reduced motion); `ui.surface` adds `captureKeys` (forwarding all keys except OS quit `Cmd/Ctrl+Q` and `Alt+F4`); `ui.frame` adds `stickyTop` (with opaque `bg-base` fallback) and native `onFileDrop`; `ui.field` adds `onPaste` (`{ hasImage, text? }`); `Popover.Open` accepts `{ x, y, offset }` without `anchorKey`.

## 11. Custom WGSL shaders and `ColorMatrix` filters

`ColorMatrix` filters (`ui.shader({ filter })` and `Shaders.SetWindowFilter` on `"content"`, `"sidebar"`, or `"timeline"`) allocate no offscreen layer, need no capability, and run on both desktop and `wasm32`. Targeting `"window"` with `Shaders.SetWindowFilter("window", ...)` requires `shaders` so an untrusted plugin cannot obscure the entire OS window (including Settings). Custom WGSL fragment shaders (`Shaders.Create`, `Load`, `Release`, `Status`, `SetWindowShader`, and `ui.shader({ shader })`) run on desktop only and also require the high-impact `shaders` capability (`capabilities = ["shaders"]`). Active window shaders and filters survive dormant VM sleep (0 MB VM heap) and are removed on `Withdraw()`, `Release()`, reload, disable, or window close.

```wgsl
// crt.wgsl (Rune injects RuneShaderIn, u_rune, rune_sample_srgb, rune_from_srgb, rune_param, rune_tex0..3)
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let strength = rune_param(0u);
    let centered = in.uv * 2.0 - vec2<f32>(1.0);
    let warp = centered * (1.0 + dot(centered, centered) * 0.04 * strength);
    let uv = warp * 0.5 + vec2<f32>(0.5);
    if (uv.x < 0.0 || uv.y < 0.0 || uv.x > 1.0 || uv.y > 1.0) {
        return vec4<f32>(0.02, 0.02, 0.02, 1.0);
    }
    let off = vec2<f32>(0.0018 * strength, 0.0);
    let r = rune_sample_srgb(uv + off).r;
    let g = rune_sample_srgb(uv).g;
    let b = rune_sample_srgb(uv - off).b;
    let scan = 1.0 - 0.12 * strength * (0.5 + 0.5 * sin(in.pos.y * 3.14159));
    let vig = clamp(1.0 - dot(centered, centered) * 0.18 * strength, 0.0, 1.0);
    return rune_from_srgb(vec4<f32>(vec3<f32>(r, g, b) * scan * vig, 1.0));
}
```

```js
const Shaders = ctx.GetService("Shaders");
const crt = Shaders.Load("crt.wgsl");
const uniforms = Shaders.Uniforms([0.8]); // live 64-float block
const handle = crt ? Shaders.SetWindowShader("window", { shader: crt, uniformId: uniforms }) : null;
// Update smoothly with zero view rebuilds:
Shaders.SetUniforms(uniforms, [0.5]);
```

- **Prelude helpers:** `u_rune.{size, pixel_size, layer_offset, layer_size, scale, time, param_count, srgb_blend}`, `rune_sample(uv)`, `rune_sample_srgb(uv)`, `rune_to_srgb(c)`, `rune_from_srgb(c)`, `rune_param(index)` (`0..63`), `rune_tex0(uv)`..`rune_tex3(uv)`, `rune_tex0_srgb(uv)`..`rune_tex3_srgb(uv)`, and `rune_tex_size(index)`.
- **Limits & caveats:** Max 64 KiB WGSL source, 16 live shaders, 64 live uniform blocks, and 16 active window shaders/filters per plugin, 64 floats per block, and 4 indexed auxiliary textures. `ColorFilterSpec.matrix` must contain exactly 20 finite numbers. Keep `clock: false` (default) for static shaders so the window stays idle. Full-window shaders allocate one offscreen render target (highest `order` wins per target: `window`, `content`, `sidebar`, `timeline`). Shaders warp pixels only; pointer hit-testing stays in layout coordinates. On `wasm32`, `ui.shader` renders children unshaded while still applying `filter`.

## 12. Worked modal-dialog architecture

For non-trivial dialogs (for example an async inspector or picker), keep state in a single explicit state machine with a monotonic `attempt` counter so stale async responses never overwrite newer state:

```js
const Dialog = ctx.GetService("Dialog");
const Server = ctx.GetService("Server");
const I18n = ctx.GetService("I18n");
const changed = ctx.CreateSignal();

let state = { tag: "idle", attempt: 0, items: [], error: "" };

function load(query) {
    const attempt = state.attempt + 1;
    state = { tag: "loading", attempt, items: state.items, error: "" };
    changed.Fire();
    if (!Server.IsLive()) {
        state = { tag: "error", attempt, items: [], error: "Server offline" };
        changed.Fire();
        return;
    }
    task.spawn(async () => {
        const res = await Server.RequestAsync("GET", `/api/find?q=${encodeURIComponent(query)}`);
        if (state.attempt !== attempt) return; // stale response
        state = res.ok
            ? { tag: "ready", attempt, items: res.json || [], error: "" }
            : { tag: "error", attempt, items: [], error: res.error || "Request failed" };
        changed.Fire();
    });
}
```

- **Overlay layers:** Register with `ctx.AddDialog({ id, render })` and open with `Dialog.Open("id")`. Use `ui.dialogHeader` with `focusReturn` on the root `ui.frame` so closing returns focus cleanly to the trigger.
- **Locale updates:** Connect `I18n.Changed` and re-register or `.Refresh()` contributions whose cached `title` or `label` was computed outside a render callback.
- **Borders & memoization:** Use `ui.frame` when borders must occupy layout space (use `ui.box` for inset rings). Hoist reactive service reads (such as `Server.IsLive()`) **above** `view.Memo` and pass their values into the memo version key so cache hits never miss invalidation.

## 13. Porting from Electron (`@opencode/plugin/gui`) to Rune

| Legacy Electron (`@opencode/plugin/gui`) | OpenCode Desktop (Rune, Contract 1.22) |
| --- | --- |
| `Plugin.define(...)` | `plugin.defineWindow((ctx) => ...)` in `init.js`/`init.ts` and `plugin.defineApp((ctx) => ...)` in `app.js` |
| `Registry.define`, `ctx.add`, `ctx.list` | `Contracts.Register(id, item)`, `Contracts.List(id)`, `Contracts.RegistryChanged(id)` |
| `Slot` | `ctx.AddSlot({ id, at, render })` (19 `SlotName` targets) |
| `Panel` | `ctx.AddPanel({ id, title, icon, render })` |
| `Command` | `ctx.AddCommand({ id, title, bind, slash, run })` |
| `MenuItem` | `ctx.AddMenuItem({ id, menu, title, icon, when, enabled, run })` (6 `MenuName` targets) |
| `MenubarItem` | `ctx.AddMenubarItem(...)` (app half) |
| `TitlebarItem` | `ctx.AddTitlebarItem({ ..., alwaysInTitlebar? })` |
| `ComposerPill` | `ctx.AddComposerPill(...)` |
| `CodeBlock` | `ctx.AddCodeBlock(...)` / `ctx.AddCodeBlockAction(...)` |
| `SettingsPage` | `ctx.AddSettingsPage(...)` / `ctx.AddSetting(...)` |
| `LinkHandler` | `ctx.AddLinkHandler(...)` |
| `Server` source | `ctx.AddServerSource(...)` (`servers` capability) |
| `Theme` | `ctx.AddTheme(...)` |
| `FileViewer` | `ctx.AddFileViewer(...)` |
| `Style` (CSS injection) | Semantic tokens on `ui.*`, `ui.frame` / `ui.canvas`, `Shaders.SetWindowFilter` (`ColorMatrix`), `ui.shader` / `Shaders.SetWindowShader` (`shaders` capability) |
| `Ipc.define` | `app.js` app half + `Contracts.Provide` / `Contracts.Use` |
| `ctx.embeds` | `ctx.GetService("Embeds")` (`embeds` capability) |
| `ctx.use(Browser)` | `Contracts.Use("browser")` (`BrowserContract`, `embeds` capability) |
| `ctx.dialogs`, `ctx.toast`, `ctx.attention` | `Dialog`, `Toast`, `Notifications`, `App.SetBadge` |
| `ctx.storage` | `Store.Value`, `Store.SessionValue` (`[[stores]]`), `Store.Memory`, `App.*DataFileAsync` |
| `ctx.desktop`, `ctx.screen.*` | `App`, `System`, `Windows.{Displays,ParentBounds}`, `Theme.{Scheme,SetScheme}` |
| `./gui-experimental` (`.cjs`) | Replace the `.cjs` bundle and point `./gui-experimental` directly at `./gui/plugin.toml` (Rune only; no dual export) |

## Change the contract

`contract.json` is the single source of truth. After you edit it, regenerate everything and check that nothing drifted:

```sh
cargo run -p opencode-plugin-spec -- --write
cargo run -p opencode-plugin-spec -- --check
```

| Output | Read by |
|---|---|
| `plugins/opencode.d.ts`, `plugins/types/*.d.ts`, `plugins/tsconfig.json` | TypeScript (`tsc`) and VS Code IntelliSense |
| `plugins/plugin.schema.json` | TOML editors |
| `crates/opencode-plugin-spec/docs/api.md` | People and models |
| `crates/opencode-plugin-spec/src/generated/*.rs` | The host: tokens, enums, spec records, node props, registry, manifest |

Keep a change within the [versioning rules](api.md#versioning): a 1.x contract only adds.

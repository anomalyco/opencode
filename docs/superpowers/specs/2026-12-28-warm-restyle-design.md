# Warm restyle of OpenCode Desktop

## Why

This fork should feel like Claude Desktop: warm, quiet, text first. It keeps OpenCode's own name and
features, and uses no Claude name, logo or licensed font.

## Approaches

1. **Theme only.** Smallest change, but the layout still reads as OpenCode.
2. **Full restyle of the existing screens (picked).** Colours, sidebar, start screen, chat and message
   box. Touches shared layout code, so upstream updates can conflict.
3. **New front end.** Full control, but every existing feature would have to be rebuilt.

## What changes

| Area | Change | Where (`packages/desktop`) |
|---|---|---|
| Colours | `warm` theme, light and dark; `themes::LAUNCH` is what a new profile starts with | `apps/desktop/assets/themes.json`, `crates/opencode-ui/src/{themes,theme_swatch,themes/web}.rs`, `features/settings/src/lib.rs` |
| Sidebar | Shown by default; rows are plain titles without the project tile | `features/settings/src/new_navigation.rs`, `shell/navigation/row/design.rs` |
| Panel | Flush to the window when wide; a narrow window keeps its outline | `shell/view/{mod,safe_area}.rs` |
| Start screen | Serif greeting by local hour; the wordmark returns while its Easter egg plays | `shell/view/draft.rs` |
| Chat | Rounder user bubble; replies in the platform's serif | `session-view/src/timeline/parts_ui.rs`, `opencode-ui/src/style.rs` |
| Message box | 18 pt corners, flat send button, model pickers beside Send | `opencode-ui/src/{style,widgets}.rs`, `shell/view/composer/toolbar.rs` |

## Constraints

- `themes::DEFAULT` stays `oc-2`: it is the base every theme is laid over, and a saved `oc-2` still
  means the original look.
- Existing profiles keep the theme and navigation they saved.
- Layout changes apply to every theme; colours only to `warm`.
- Body, link and syntax text in `warm` meets 4.5:1 on its background.
- `packages/desktop` has no automated tests by policy: verify with guardrails, clippy and rendered scenes.

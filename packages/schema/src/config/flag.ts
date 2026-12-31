export * as ConfigFlag from "./flag.js"

/** The `OPENCODE_FLAGS` entry that enables all flags except opt-in-only flags, as in `all,-media_blob`. */
export const wildcard = "all"

/**
 * Flags default to on in local and dev builds and off in releases, except for `optInOnly` flags, which must be
 * named explicitly in `experimental.<key>` or `OPENCODE_FLAGS`, and `defaultOn` flags, which are on in every build.
 * Read a flag with Core's `Flag.enabled("<key>")`.
 */
export const registry = {
  todo: "Enable the experimental todowrite tool. Off by default in every build, including local and dev; opt in with OPENCODE_FLAGS=todo or experimental.todo: true.",
  media_blob: "Store new session media once in a deduplicated blob table instead of inline in every message row.",
  session_asset:
    "List the images, videos, audio and documents a session shows at GET /api/experimental/session/:sessionID/asset, from a server-side index that session.asset.* events keep current.",
  session_view:
    "Read a session as compact messages at GET /api/experimental/session/:sessionID/view/message, with tool calls, reasoning and synthetic messages reduced to what a transcript shows and their full content loaded one part at a time.",
  artifacts: "Enable experimental artifacts backed by pluggable providers.",
  console_watches:
    "Watch Slack threads, GitHub pull requests, issues, commits and Actions runs, and the workspace's MCP servers' events through OpenCode Console, and wake sessions when they change.",
  model_promotions:
    "Send a model's promotion from models.dev with it (free, or a share off its price until a day), for the model picker to show what's on offer.",
  model_speeds:
    "Offer a model's faster and slower service tiers (fast, flex…) as speeds of that model: one entry in the model picker with a speed selector, instead of a separate entry per tier such as gpt-5.5-fast.",
  full_codemode:
    "Run built-in file, shell, and websearch tools through Code Mode's execute tool. Defaults to on for every model in local and dev builds and only for supported model families in releases. Set true for all models, false to disable, or a map of model or family glob patterns to booleans; models the map doesn't match keep the default.",
  codemode_repl:
    "Keep Code Mode top-level declarations alive across execute calls within a session, persisted to SQLite with lazy unloading of cold bindings. Requires full_codemode.",
  codemode_agents:
    "Let Code Mode scripts start subagents with agent() and make single model calls with llm(), each optionally returning a value checked against a schema, so one script can fan work out, verify it and combine the results.",
  devices:
    "Pair workers and clients with four-word codes over P2P, manage paired devices under /api/experimental/device, and let tool paths name a worker device, as in gpu:/work/train.py.",
  home_memory:
    "Give sessions a shared global memory/, docs/ and scripts/ workspace the agent can use freely, tidied by a daily maintenance session that reads recent conversations across projects.",
  project_overlay:
    "Load a personal config dir for each project from ~/.config/opencode/project/<project-id>/, read like an extra .opencode dir that ranks above the repo's own.",
  sqlite_fts:
    "Build an SQLite full-text index of session titles and message text in the background, and enable the opencode.session.search and opencode.session.read tools. The index covers every session in the database and starts while any loaded location enables it; SQLite keeps it current from then on, also after this is turned off.",
  portkey:
    "Offer Portkey in /connect and load the models a Portkey API key can use from its Model Catalog, with limits, capabilities and prices from models.dev.",
  bifrost:
    "Offer Bifrost in /connect and load the models a Bifrost virtual key can use from the gateway, with its limits and prices and capabilities from models.dev.",
  rich_media:
    "In the TUI, show videos inline, in a fullscreen viewer and in picture-in-picture, and attach videos to prompts.",
  mcp_apps:
    "Show MCP Apps (the io.modelcontextprotocol/ui extension) in the desktop app: the interactive view an MCP server attaches to a tool draws in a sandboxed frame under the call, and can call that server's tools with the session's permissions. Tools the server shows only to its app are hidden from the model.",
  sidebar_multi_select:
    "In the desktop and web app sidebar, select several sessions or tabs with shift-click and cmd/ctrl-click and act on them together: archive, delete, pin, mute, mark read, regenerate titles and close tabs.",
  side_threads:
    "Turn /btw into side threads: each question forks the session's current context into a thread you can follow up in, that can read, search and browse, blocks edit tools (shell follows the session's rules), can hand work to the main session, and stays listed under its session.",
  remote_gui_plugins:
    "Serve and load Psychoscript ./gui-experimental plugin bundles for remote servers and the web app. Off by default in every build, including local and dev; opt in with OPENCODE_FLAGS=remote_gui_plugins or experimental.remote_gui_plugins: true.",
} as const satisfies Record<string, string>
export type Key = keyof typeof registry

/** Flags the server reports to clients at `GET /api/experimental/flag`, so they can adapt their UI. */
export const ui: readonly Key[] = [
  "full_codemode",
  "mcp_apps",
  "sidebar_multi_select",
  "side_threads",
  "remote_gui_plugins",
  "devices",
]

/** Flags that default to on in every build, including releases. */
export const defaultOn: ReadonlySet<Key> = new Set(["full_codemode"])

export const optInOnly: ReadonlySet<Key> = new Set(["todo", "model_speeds", "remote_gui_plugins"])

/** Flags that stay off outside local and dev builds, whatever `OPENCODE_FLAGS` or config say. */
export const localOnly: ReadonlySet<Key> = new Set()

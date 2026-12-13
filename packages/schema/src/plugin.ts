export * as Plugin from "./plugin.js"

import { Schema } from "effect"
import { ephemeral, inventory } from "./event.js"
import { optional } from "./schema.js"

export const ID = Schema.String.pipe(Schema.brand("Plugin.ID"), Schema.annotate({ identifier: "Plugin.ID" }))
export type ID = typeof ID.Type

export const Source = Schema.Union([
  Schema.Struct({ type: Schema.Literal("builtin") }),
  Schema.Struct({
    type: Schema.Literal("package"),
    target: Schema.String,
    version: Schema.String.pipe(optional),
    outdated: Schema.Literal(true).pipe(optional),
    updating: Schema.Literal(true).pipe(optional),
  }),
  Schema.Struct({ type: Schema.Literal("local"), path: Schema.String }),
  Schema.Struct({ type: Schema.Literal("sdk") }),
]).annotate({ identifier: "Plugin.Source" })
export type Source = typeof Source.Type

export const Features = Schema.Struct({
  server: Schema.Literal(true).pipe(optional),
  tui: Schema.Literal(true).pipe(optional),
  rpc: Schema.Literal(true).pipe(optional),
  /** The package exports `./gui-experimental`, the GUI entrypoint the desktop app inspects. */
  gui: Schema.Literal(true).pipe(optional),
}).annotate({ identifier: "Plugin.Features" })
export type Features = typeof Features.Type

/**
 * A plugin's `./gui-experimental` descriptor: either a Psychoscript plugin directory (`plugin.toml`) or a legacy
 * Electron CommonJS bundle (`.cjs`/`.js`).
 */
export const GuiBundle = Schema.Union([
  Schema.Struct({
    format: Schema.Literal("psychoscript"),
    /** Absolute path to the Psychoscript plugin directory containing `plugin.toml`. */
    directory: Schema.String,
    /** Absolute path to the Psychoscript `plugin.toml` manifest. */
    manifest: Schema.String,
    /** An opaque value that changes whenever the plugin, its options, or its GUI files change. */
    revision: Schema.String,
    /** The plugin's options from its `opencode.json` entry, as its server entry receives them. */
    options: Schema.Record(Schema.String, Schema.Json),
  }),
  Schema.Struct({
    format: Schema.Literal("legacy-cjs"),
    /** Absolute path to the legacy CommonJS GUI bundle file. */
    file: Schema.String,
    /** An opaque value that changes whenever the plugin or its legacy bundle changes. */
    revision: Schema.String,
  }),
]).annotate({ identifier: "Plugin.GuiBundle" })
export type GuiBundle = typeof GuiBundle.Type

export const State = Schema.Union([
  Schema.Struct({ status: Schema.Literal("active") }),
  Schema.Struct({ status: Schema.Literal("failed"), error: Schema.String, ref: Schema.String.pipe(optional) }),
]).annotate({ identifier: "Plugin.State" })
export type State = typeof State.Type

export interface Info extends Schema.Schema.Type<typeof Info> {}
export const Info = Schema.Struct({
  id: ID.pipe(optional),
  source: Source,
  features: Features,
  state: State,
}).annotate({ identifier: "Plugin.Info" })

const Updated = ephemeral({
  type: "plugin.updated",
  schema: {},
})
export const Event = { Updated, Definitions: inventory(Updated) }

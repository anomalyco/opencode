export * as Plugin from "./service.js"

// The service tag lives apart from the layer so Session entry points can wait on activation without
// importing the plugin host, which itself depends on Session.
import { Plugin } from "@opencode/schema/plugin"
import type { Plugin as PluginDefinition } from "@opencode/plugin/effect/plugin"
import { Context, type Effect, type Exit } from "effect"

export interface Interface {
  readonly activate: (plugins: readonly Generation[], failures?: readonly Failure[]) => Effect.Effect<void>
  readonly list: () => Effect.Effect<Plugin.Info[]>
  /** An active plugin's `./gui-experimental` descriptor, or undefined when it exports none. */
  readonly gui: (id: Plugin.ID) => Effect.Effect<Plugin.GuiBundle | undefined>
  readonly close: (exit: Exit.Exit<unknown, unknown>) => Effect.Effect<void>
  /** Wait for announced updates and activation to settle; failures remain in the inventory. */
  readonly awaitActivation: Effect.Effect<void>
  /** Keep readiness pending while preparing an update. Run the returned Effect to release it. */
  readonly hold: () => Effect.Effect<Effect.Effect<void>>
}

export type Failure = Plugin.Info & { readonly state: Extract<Plugin.State, { readonly status: "failed" }> }

/**
 * Internal `./gui-experimental` generation metadata combining the wire descriptor with the canonical package root and
 * raw path identity validated at load time so `Plugin.gui` can re-verify containment for retained generations.
 */
export type GuiDescriptor =
  | (Extract<Plugin.GuiBundle, { readonly format: "psychoscript" }> & {
      readonly packageRoot: string
      readonly rawPackageRoot: string
      readonly rawDirectory: string
      readonly rawManifest: string
    })
  | (Extract<Plugin.GuiBundle, { readonly format: "legacy-cjs" }> & {
      readonly packageRoot: string
      readonly rawPackageRoot: string
      readonly rawFile: string
    })

export type Generation = PluginDefinition & {
  readonly revision: string
  readonly source?: Plugin.Source
  readonly features?: Plugin.Features
  /**
   * The package's `./gui-experimental` descriptor: either a Psychoscript `plugin.toml` directory (with options and an
   * opaque revision) or a legacy CommonJS `.cjs`/`.js` descriptor. A change to GUI files alone reloads the GUI in
   * the app without restarting the server entry.
   */
  readonly gui?: GuiDescriptor
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Plugin") {}

/**
 * Session entry points wait here before reading plugin-provided state such as commands, skills, hooks,
 * and the model catalog. A cold Location activates its plugins asynchronously, so without the wait an
 * early request observes an empty registry and admits or fails work the plugins would have shaped.
 */
export const awaitActivation = Service.use((plugins) => plugins.awaitActivation)

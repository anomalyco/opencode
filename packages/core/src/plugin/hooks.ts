export * as PluginHooks from "./hooks.js"

import type { AISDKHooks } from "@opencode/plugin/effect/aisdk"
import type { SessionHooks, SessionRequestMessage } from "@opencode/plugin/effect/session"
import type { ShellHooks } from "@opencode/plugin/effect/shell"
import type { ToolFailures, ToolHooks } from "@opencode/plugin/effect/tool"
import type { ModelHookOptions } from "@opencode/plugin/effect/registration"
import type { PermissionHooks } from "@opencode/plugin/effect/permission"
import type { PushHooks } from "@opencode/plugin/effect/push"
import { Context, Effect, Layer, Scope } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { SessionHookMessage } from "../session/hook-message.js"
import { State } from "../state.js"

export interface Domains {
  readonly aisdk: AISDKHooks
  readonly session: SessionHooks
  readonly permission: PermissionHooks
  readonly push: PushHooks
  readonly shell: ShellHooks
  readonly tool: ToolHooks
}

type NoFailures<Spec> = { readonly [Name in keyof Spec]: never }

// Failure channel for each hook event. Only tool execute.before may fail: a Tool.Error rejects the call before it runs.
interface Failures extends Record<keyof Domains, unknown> {
  readonly aisdk: NoFailures<AISDKHooks>
  readonly session: NoFailures<SessionHooks>
  readonly permission: NoFailures<PermissionHooks>
  readonly push: NoFailures<PushHooks>
  readonly shell: NoFailures<ShellHooks>
  readonly tool: ToolFailures
}

const MESSAGE_HOOKS = new Set<PropertyKey>(["context", "compaction", "generate", "title"])

type Callback<Event, Error> = (event: Event) => Effect.Effect<void, Error>
type Options = ModelHookOptions & { readonly pluginID?: string }
type Entry = {
  readonly callback: Function
  readonly options?: Options
  readonly order: number
}

const eventProviderID = (event: unknown) => {
  if (typeof event !== "object" || event === null || !("model" in event)) return undefined
  const model = event.model
  if (typeof model !== "object" || model === null || !("providerID" in model)) return undefined
  return typeof model.providerID === "string" ? model.providerID : undefined
}

export interface Interface {
  readonly has: <Domain extends keyof Domains>(
    domain: Domain,
    name: keyof Domains[Domain] & keyof Failures[Domain],
    providerID?: string,
    history?: boolean,
  ) => Effect.Effect<boolean>
  readonly register: <Domain extends keyof Domains, Name extends keyof Domains[Domain] & keyof Failures[Domain]>(
    domain: Domain,
    name: Name,
    callback: Callback<Domains[Domain][Name], Failures[Domain][Name]>,
    options?: Options,
  ) => Effect.Effect<State.Registration, never, Scope.Scope>
  readonly trigger: <Domain extends keyof Domains, Name extends keyof Domains[Domain] & keyof Failures[Domain]>(
    domain: Domain,
    name: Name,
    event: Domains[Domain][Name],
  ) => Effect.Effect<Domains[Domain][Name], Failures[Domain][Name]>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/PluginHooks") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const callbacks = new Map<string, Entry[]>()
    const key = (domain: keyof Domains, name: PropertyKey) => `${domain}.${String(name)}`

    let order = 0
    const register: Interface["register"] = Effect.fn("PluginHooks.register")(
      function* (domain, name, callback, options) {
        const scope = yield* Scope.Scope
        const id = key(domain, name)
        let active = true
        const entry = { callback, options, order: order++ }
        callbacks.set(id, [...(callbacks.get(id) ?? []), entry])
        const dispose = Effect.sync(() => {
          if (!active) return
          active = false
          const next = (callbacks.get(id) ?? []).filter((item) => item !== entry)
          if (next.length === 0) callbacks.delete(id)
          else callbacks.set(id, next)
        })
        yield* Scope.addFinalizer(scope, dispose)
        return { dispose }
      },
    )

    const inherits = (domain: keyof Domains, name: PropertyKey, history?: boolean) =>
      domain === "session" && (name === "compaction" || (name === "generate" && history !== false))
    const applies = (entry: Entry, providerID?: string) =>
      entry.options?.providerID === undefined || entry.options.providerID === providerID

    // A matching specialized hook replaces only its own plugin's context hooks. Merge in registration
    // order so a shared edit stays in the same place relative to other plugins' edits.
    const withContext = (explicit: Entry[], providerID?: string) => {
      const owners = new Set(
        explicit.filter((entry) => applies(entry, providerID)).map((entry) => entry.options?.pluginID),
      )
      const shared = (callbacks.get("session.context") ?? []).filter((entry) => !owners.has(entry.options?.pluginID))
      return shared.length ? [...explicit, ...shared].sort((a, b) => a.order - b.order) : explicit
    }

    const trigger: Interface["trigger"] = Effect.fnUntraced(function* (domain, name, event) {
      const entries = callbacks.get(key(domain, name)) ?? []
      const history = name === "generate" ? (event as SessionHooks["generate"]).history : undefined
      const selected = inherits(domain, name, history) ? withContext(entries, eventProviderID(event)) : entries
      for (const entry of selected) {
        if (entry.options?.providerID !== undefined && entry.options.providerID !== eventProviderID(event)) continue
        const result: Effect.Effect<void, Failures[typeof domain][typeof name]> = entry.callback(event)
        yield* result
        // The next plugin sees `providerMetadata` too, even if this one rebuilt messages with `@opencode/ai` constructors.
        // Only objects carrying `native` change; the rest keep their identity.
        if (domain === "session" && MESSAGE_HOOKS.has(name)) {
          const hooked = event as { messages: Array<SessionRequestMessage> }
          hooked.messages = hooked.messages.map(SessionHookMessage.toHook)
        }
      }
      return event
    })

    const has: Interface["has"] = (domain, name, providerID, history) =>
      Effect.sync(() => {
        const matches = (entry: Entry) => applies(entry, providerID)
        if (callbacks.get(key(domain, name))?.some(matches)) return true
        return inherits(domain, name, history) && !!callbacks.get("session.context")?.some(matches)
      })

    return Service.of({ has, register, trigger })
  }),
)

export const node = makeLocationNode({ service: Service, layer, deps: [] })

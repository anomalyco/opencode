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
  readonly owner: string | symbol
  readonly providerID?: string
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
        // Only registrations with an explicit owner can replace one another.
        const entry = {
          callback,
          owner: options?.pluginID ?? Symbol(),
          providerID: options?.providerID,
          order: order++,
        }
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

    // Per plugin and provider, choose one hook family: explicit > inherited context > none.
    // Only compaction and generation with history inherit.
    const select = (domain: keyof Domains, name: PropertyKey, providerID?: string, history?: boolean) => {
      const applies = (entry: Entry) => entry.providerID === undefined || entry.providerID === providerID
      const entries = callbacks.get(key(domain, name))?.filter(applies) ?? []
      if (domain !== "session" || !(name === "compaction" || (name === "generate" && history !== false))) return entries

      const context = callbacks.get("session.context")?.filter(applies) ?? []
      if (!entries.length) return context
      if (!context.length) return entries

      // An override occupies its plugin's first matching context position, even when registered
      // later. Callbacks within that override keep their own order. Auxiliary-only hooks stay put.
      const owners = new Set(entries.map((entry) => entry.owner))
      const slots = new Map<Entry["owner"], number>()
      const selected = [...entries]
      for (const entry of context) {
        if (!owners.has(entry.owner)) {
          selected.push(entry)
          continue
        }
        if (!slots.has(entry.owner)) slots.set(entry.owner, entry.order)
      }
      const position = (entry: Entry) => slots.get(entry.owner) ?? entry.order
      return selected.sort((a, b) => position(a) - position(b) || a.order - b.order)
    }

    const trigger: Interface["trigger"] = Effect.fnUntraced(function* (domain, name, event) {
      const history =
        domain === "session" && name === "generate" ? (event as SessionHooks["generate"]).history : undefined
      for (const entry of select(domain, name, eventProviderID(event), history)) {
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
      Effect.sync(() => select(domain, name, providerID, history).length > 0)

    return Service.of({ has, register, trigger })
  }),
)

export const node = makeLocationNode({ service: Service, layer, deps: [] })

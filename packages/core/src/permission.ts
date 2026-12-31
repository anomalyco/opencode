export * as Permission from "./permission.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import { isRecord } from "@opencode/util/record"
import path from "node:path"
import { isDeepStrictEqual } from "node:util"
import { Context, Deferred, Effect, Exit, Layer, Option, Schema, Scope, Stream } from "effect"
import { Permission } from "@opencode/schema/permission"
import type { Tool } from "@opencode/schema/tool"
import { Bus } from "./bus.js"
import { Config } from "./config.js"
import { Environment } from "./environment/index.js"
import { EnvironmentPath } from "./environment/path.js"
import { Flag } from "./flag.js"
import { Location } from "./location.js"
import { Machines } from "./machine/machines.js"
import { ManagedPolicy } from "./managed-policy.js"
import { Agent } from "./agent.js"
import type { AbsolutePath } from "./schema.js"
import { SessionErrors } from "./session/error.js"
import { SessionEvent } from "./session/event.js"
import { Interaction } from "./session/interaction.js"
import { InteractionSettlement } from "./session/interaction-settlement.js"
import { SessionSchema } from "./session/schema.js"
import { SessionStore } from "./session/store.js"
import { SessionSide } from "./session/side.js"
import { PermissionPolicy } from "./permission/policy.js"
import { PermissionSaved } from "./permission/saved.js"
import { PluginHooks } from "./plugin/hooks.js"

export * as Policy from "./permission/policy.js"
const PermissionEffect = Permission.Effect
export { PermissionEffect as Effect }
export { Rule, Ruleset } from "@opencode/schema/permission"
const missingAgentPermissions: Permission.Ruleset = [{ action: "*", resource: "*", effect: "deny" }]

export const ID = Permission.ID
export type ID = typeof ID.Type

export const Source = Permission.Source
export type Source = typeof Source.Type

export const Request = Permission.Request
export type Request = typeof Request.Type

export const Reply = Permission.Reply
export type Reply = typeof Reply.Type

export interface AssertInput extends Omit<Request, "id" | "message"> {
  readonly id?: ID
  readonly agent?: Agent.ID
}

export type Aliases = Readonly<Record<string, readonly string[]>>

export interface AssertOptions {
  /** Exact alternate forms for `resources`; when omitted, relative `read`/`edit` resources resolve lexically. */
  readonly aliases?: Aliases
  /** Base directory for resolving relative `read`/`edit` resources when `aliases` is omitted. */
  readonly directory?: AbsolutePath
}

/** The requester fields of a permission request made by a tool call. */
export const invocation = (context: Pick<Tool.Context, "sessionID" | "agent" | "messageID" | "id">) => ({
  sessionID: context.sessionID,
  agent: context.agent,
  source: { type: "tool" as const, messageID: context.messageID, id: context.id },
})

export interface ReplyInput {
  readonly requestID: ID
  readonly reply: Reply
  readonly message?: string
}

export interface AskResult {
  readonly id: ID
  readonly effect: Permission.Effect
}

export { Event } from "@opencode/schema/permission"

/**
 * Rules that settle a request which would otherwise ask, for work nobody is present to answer, such as a schedule's
 * check. A request they do not allow is denied. Configured denies still win, as they are evaluated first.
 */
export const Unattended = Context.Reference<Permission.Ruleset | undefined>("@opencode/Permission/Unattended", {
  defaultValue: () => undefined,
})

export class DeclinedError extends Schema.TaggedError<DeclinedError>()("Permission.DeclinedError", {}) {}

export class CancelledError extends Schema.TaggedError<CancelledError>()("Permission.CancelledError", {}) {
  override get message() {
    return "Permission request cancelled because the location shut down."
  }
}

export class CorrectedError extends Schema.TaggedError<CorrectedError>()("Permission.CorrectedError", {
  feedback: Schema.String,
}) {
  override get message() {
    return this.feedback
  }
}

export class BlockedError extends Schema.TaggedError<BlockedError>()("Permission.BlockedError", {
  rules: Permission.Ruleset,
  permission: Schema.String,
  resources: Schema.Array(Schema.String),
  reason: Schema.String.pipe(Schema.optional),
}) {
  override get message() {
    return this.reason ?? `Permission denied: ${this.permission}`
  }
}

export class NotFoundError extends Schema.TaggedError<NotFoundError>()("Permission.NotFoundError", {
  requestID: ID,
}) {}

export class AlreadyExistsError extends Schema.TaggedError<AlreadyExistsError>()("Permission.AlreadyExistsError", {
  requestID: ID,
}) {
  override get message() {
    return `Permission request already pending: ${this.requestID}`
  }
}

export type Error = BlockedError | CorrectedError

export { type EvaluateOptions, ignoresCase, pathActions } from "./permission/policy.js"

/** Path case-sensitivity options for the enclosing Location and any paired machines. */
export const evaluateOptions = Effect.gen(function* () {
  const environment = Option.getOrUndefined(yield* Effect.serviceOption(Environment.Service))
  const location = Option.getOrUndefined(yield* Effect.serviceOption(Location.Service))
  const machines = Option.getOrUndefined(yield* Effect.serviceOption(Machines.Service))
  const isServerLocation =
    (!environment || environment.id === Environment.localID) && location?.workspaceID === undefined
  const caseInsensitive = locationCaseInsensitive(environment, location)
  const machineCaseInsensitive =
    isServerLocation && machines
      ? (machine: string) => machines.caseInsensitive(Environment.ID.make(machine))
      : undefined
  if (caseInsensitive === undefined && machineCaseInsensitive === undefined) return undefined
  return {
    ...(caseInsensitive !== undefined ? { caseInsensitive } : {}),
    ...(machineCaseInsensitive ? { machineCaseInsensitive } : {}),
  } satisfies PermissionPolicy.EvaluateOptions
})

function locationCaseInsensitive(environment?: Environment.Interface, location?: Location.Interface) {
  if (environment && !environment.local) return environment.caseInsensitive ?? environment.path === path.win32
  if (location?.workspaceID !== undefined) return false
  return environment?.caseInsensitive
}

/**
 * What "Allow always" saves for a web URL: its site, so approving one page doesn't allow every URL. Rules match the URL
 * as written, so the site is kept as written, with and without a path. The site ends where URL parsing ends it,
 * including at `\`, which parsers treat as `/`. A URL with credentials or whitespace in its site
 * (`https://opencode.ai@evil.com` goes to evil.com) saves only itself. Rules treat `*` and `?` as wildcards, so a site
 * with either, such as `https://*`, gets no pattern, and neither does an unusual URL with either: no "Allow always".
 */
export function site(url: string) {
  const origin = /^https?:\/\/[^/\\?#@\s*]+(?=[/\\?#]|$)/i.exec(url)?.[0]
  if (origin) return [origin, `${origin}/*`]
  return /[*?]/.test(url) ? [] : [url]
}

export function evaluate(action: string, resource: string, ...rulesets: Permission.Ruleset[]): Permission.Rule {
  return PermissionPolicy.evaluate(PermissionPolicy.fromRules(...rulesets), action, resource)
}

/** True when every resource for `action` is denied; trailing narrow denies preserve a blanket deny while any `allow` or `ask` keeps the action reachable. */
export function isActionDenied(action: string, ...rulesets: Permission.Ruleset[]): boolean {
  return PermissionPolicy.isActionDenied(PermissionPolicy.fromRules(...rulesets), action)
}

export interface Interface {
  readonly close: Effect.Effect<void>
  readonly ask: (
    input: AssertInput,
    options?: AssertOptions,
  ) => Effect.Effect<AskResult, SessionErrors.NotFoundError | AlreadyExistsError>
  readonly assert: (
    input: AssertInput,
    options?: AssertOptions,
  ) => Effect.Effect<void, Error | SessionErrors.NotFoundError>
  /** Reattach a suspended tool to its original request before rechecking its permissions. */
  readonly restore?: (
    request: Request,
    agent: Agent.ID,
  ) => Effect.Effect<void, DeclinedError | CancelledError | CorrectedError>
  /** Fails only when the rules deny the request; never asks the user. */
  readonly assertNotDenied: (
    input: AssertInput,
    options?: AssertOptions,
  ) => Effect.Effect<void, BlockedError | SessionErrors.NotFoundError>
  /** True only when the rules already allow the request; never asks the user. */
  readonly allows: (input: AssertInput, options?: AssertOptions) => Effect.Effect<boolean, SessionErrors.NotFoundError>
  readonly reply: (input: ReplyInput) => Effect.Effect<void, NotFoundError>
  readonly get: (id: ID) => Effect.Effect<Request | undefined>
  readonly forSession: (sessionID: SessionSchema.ID) => Effect.Effect<ReadonlyArray<Request>>
  readonly list: () => Effect.Effect<ReadonlyArray<Request>>
  /**
   * Marks `call` as made by `parent`, such as a call inside a Code Mode program. It has an ID of its own but no row,
   * so until the scope closes, requests naming it as their source show on `parent`'s row.
   */
  readonly nested: (call: Tool.CallID, parent: Tool.CallID) => Effect.Effect<void, never, Scope.Scope>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Permission") {}

interface Pending {
  readonly request: Request
  readonly agent?: Agent.ID
  readonly save?: readonly string[]
  readonly aliases?: PermissionPolicy.EvaluateOptions["aliases"]
  readonly deferred: Deferred.Deferred<void, DeclinedError | CancelledError | CorrectedError>
  readonly owner?: Interaction.Call
  suspended?: boolean
  /** Its tool stopped waiting, so a failed reply must not make it pending again. */
  over?: boolean
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const config = yield* Config.Service
    const environment = yield* Environment.Service
    const flags = yield* Flag.Service
    const location = yield* Location.Service
    const currentWorkingDirectory = yield* Environment.workingDirectoryResolver
    const agents = yield* Agent.Service
    const sessions = yield* SessionStore.Service
    const saved = yield* PermissionSaved.Service
    const hooks = yield* PluginHooks.Service
    const options = yield* evaluateOptions
    const pending = new Map<ID, Pending>()
    const parents = new Map<string, Tool.CallID>()
    /** Claimed requests whose reply is being published. If that fails they are pending again, so their IDs stay taken. */
    const settling = new Set<ID>()
    let closed = false

    const remove = (item: Pending) => pending.get(item.request.id) === item && pending.delete(item.request.id)

    /** Whether the request was still pending. Only whoever takes it settles it, so its reply is published once. */
    const claim = (item: Pending) => {
      if (!remove(item)) return false
      settling.add(item.request.id)
      return true
    }

    const stop = (item: Pending) =>
      Effect.sync(() => {
        item.over = true
        // Only the tool that removed a still-unanswered request can park it. A reply
        // may already own the request while publishing its event.
        if (item.suspended || (remove(item) && item.owner?.suspend())) return
        if (item.owner) item.owner.waiting = undefined
      })

    /** Publishes the reply of a claimed request. If that fails nobody was told, so the request can be answered again. */
    const announce = (item: Pending, reply: Reply) =>
      Interaction.consume(item.owner).pipe(
        Effect.andThen(
          bus.publish(Permission.Event.Replied, {
            sessionID: item.request.sessionID,
            requestID: item.request.id,
            reply,
          }),
        ),
        Effect.onError(() => {
          if (closed) return Deferred.fail(item.deferred, new CancelledError())
          // In the same tick as the check, so `close` can't miss it.
          if (!item.over) pending.set(item.request.id, item)
          return Effect.void
        }),
        Effect.ensuring(Effect.sync(() => settling.delete(item.request.id))),
      )

    const close = Effect.gen(function* () {
      closed = true
      const exits = yield* Effect.forEach(Array.from(pending.values()), (item) => {
        if (!claim(item)) return Effect.succeed(Exit.void)
        if (item.owner?.suspend()) {
          item.suspended = true
          settling.delete(item.request.id)
          return Deferred.interrupt(item.deferred).pipe(Effect.as(Exit.void))
        }
        return announce(item, "reject").pipe(
          Effect.asVoid,
          Effect.ensuring(Deferred.fail(item.deferred, new CancelledError())),
          Effect.exit,
        )
      })
      const failed = exits.find(Exit.isFailure)
      if (failed) return yield* Effect.failCause(failed.cause)
    }).pipe(Effect.uninterruptible)
    yield* Effect.addFinalizer(() => close)

    const savedPolicy = Effect.fnUntraced(function* () {
      return PermissionPolicy.fromRules(
        (yield* saved.list({ projectID: location.project.id })).map(
          (item): Permission.Rule => ({
            action: item.action,
            resource: item.resource,
            effect: "allow",
          }),
        ),
      )
    })

    const configured = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, agentID?: Agent.ID) {
      const session = yield* sessions.get(sessionID)
      if (!session) return yield* new SessionErrors.NotFoundError({ sessionID })
      const agent = yield* agents.resolve(agentID ?? session.agent)
      return {
        side: !!session.fork && (yield* sessions.sideParent(sessionID)) !== undefined,
        policy: PermissionPolicy.fromRules(agent?.permissions ?? missingAgentPermissions, session.permissions ?? []),
      }
    })

    const nested: Interface["nested"] = (call, parent) =>
      Effect.acquireRelease(
        // A call nested in a nested call shows on the row the outer one shows on.
        Effect.sync(() => void parents.set(call, parents.get(parent) ?? parent)),
        () => Effect.sync(() => void parents.delete(call)),
      )

    function row(source: AssertInput["source"]) {
      const parent = source && parents.get(source.id)
      return parent ? { ...source, id: parent } : source
    }

    const resolveDirectory = Effect.map(currentWorkingDirectory, (cwd) =>
      cwd.environment.id === environment.id ? cwd.absolute : location.directory,
    )

    const resolveAliases = Effect.fnUntraced(function* (
      input: AssertInput,
      assertOptions?: AssertOptions,
    ): Effect.fn.Return<PermissionPolicy.EvaluateOptions["aliases"]> {
      if (input.action !== "read" && input.action !== "edit") return undefined
      if (assertOptions?.aliases !== undefined) return exactAliases(assertOptions.aliases)
      const directory = assertOptions?.directory ?? (yield* resolveDirectory)
      const crossEnvironment = (yield* flags.enabled("machines")) && environment.id === Environment.localID
      return pathAliases(environment.path, directory, crossEnvironment)
    })

    const evaluateInput = Effect.fnUntraced(function* (
      input: AssertInput,
      assertOptions?: AssertOptions,
      resolved?: PermissionPolicy.EvaluateOptions["aliases"],
    ) {
      const aliases = resolved ?? (yield* resolveAliases(input, assertOptions))
      const evaluationOptions = aliases === undefined ? options : { ...options, aliases }
      const statements = ManagedPolicy.statements(yield* config.entries())
      const configuration = yield* configured(input.sessionID, input.agent)
      const base = configuration.policy
      // Refused when the tool runs, not hidden from the request, so a side thread keeps the main session's tools and
      // with them its cached prompt prefix.
      if (configuration.side && SessionSide.refused(input.action, input.resources))
        return { effect: "deny" as const, message: SessionSide.refusal, policy: base }
      if (PermissionPolicy.evaluateAll(base, input.action, input.resources, evaluationOptions) === "deny")
        return { effect: "deny" as const, policy: base }
      const policy = ManagedPolicy.toolPolicy(statements, input, evaluationOptions)
      if (policy?.effect === "deny") return { effect: "deny" as const, message: policy.message, policy: base }
      const saveDenied = ManagedPolicy.saveDenied(statements, input, evaluationOptions)
      const effective = saveDenied ? base : PermissionPolicy.fallback(base, yield* savedPolicy())
      const effect = PermissionPolicy.evaluateAll(effective, input.action, input.resources, evaluationOptions)
      const event = yield* hooks.trigger("permission", "evaluate", {
        sessionID: input.sessionID,
        agent: input.agent,
        action: input.action,
        resources: input.resources,
        metadata: input.metadata,
        source: row(input.source),
        effect,
      })
      const unattended = yield* Unattended
      if (event.effect !== "deny" && policy?.effect === "ask") {
        if (unattended === undefined)
          return { effect: "ask" as const, message: event.message, policy: effective, required: true, aliases }
        return {
          effect: "deny" as const,
          message: `Permission ${input.action} needs approval, and nobody is present to give it`,
          policy: effective,
        }
      }
      const save = saveDenied ? undefined : input.save
      if (event.effect !== "ask" || unattended === undefined)
        return { effect: event.effect, message: event.message, policy: effective, save, aliases }
      // When an evaluate hook downgraded `allow` to `ask`, unattended rules must explicitly allow the request
      // rather than inheriting the pre-hook `allow` from `effective`.
      const settled =
        effect === "ask" ? PermissionPolicy.override(effective, unattended) : PermissionPolicy.fromRules(unattended)
      if (PermissionPolicy.evaluateAll(settled, input.action, input.resources, evaluationOptions) === "allow")
        return { effect: "allow" as const, policy: effective }
      return {
        effect: "deny" as const,
        message: `Permission ${input.action} needs approval, and nobody is present to give it`,
        policy: effective,
      }
    })

    const blocked = (
      input: AssertInput,
      result: { readonly policy: PermissionPolicy.Policy; readonly message?: string },
    ) =>
      new BlockedError({
        rules: PermissionPolicy.relevant(result.policy, input.action),
        permission: input.action,
        resources: input.resources,
        reason: result.message,
      })

    function request(
      input: AssertInput,
      result: { readonly message?: string; readonly required?: boolean; readonly save?: readonly string[] },
    ): Request {
      const base = input.metadata && withoutUndefined(input.metadata)
      const metadata = result.required ? { ...base, required: true } : base
      return {
        id: input.id ?? ID.create(),
        sessionID: input.sessionID,
        action: input.action,
        resources: input.resources,
        save: result.save,
        metadata,
        source: row(input.source),
        message: result.message,
      }
    }

    const create = (
      request: Request,
      agent?: Agent.ID,
      save?: readonly string[],
      aliases?: PermissionPolicy.EvaluateOptions["aliases"],
      owner?: Interaction.Call,
    ) =>
      Effect.uninterruptible(
        Effect.gen(function* () {
          const deferred = yield* Deferred.make<void, DeclinedError | CancelledError | CorrectedError>()
          const item: Pending = { request, agent, save, aliases, deferred, owner }
          if (closed) {
            item.suspended = owner?.suspend()
            yield* item.suspended ? Deferred.interrupt(deferred) : Deferred.fail(deferred, new CancelledError())
            return item
          }
          if (pending.has(request.id) || settling.has(request.id))
            return yield* new AlreadyExistsError({ requestID: request.id })
          pending.set(request.id, item)
          yield* bus.publish(Permission.Event.Asked, request).pipe(Effect.onError(() => stop(item)))
          return item
        }),
      )

    const ask = Effect.fn("Permission.ask")(function* (input: AssertInput, assertOptions?: AssertOptions) {
      if (closed) return { id: input.id ?? ID.create(), effect: "deny" as const }
      const result = yield* evaluateInput(input, assertOptions)
      const value = request(input, result)
      if (result.effect === "ask") yield* create(value, input.agent, input.save, result.aliases)
      return { id: value.id, effect: result.effect }
    })

    // Match the caller before row() flattens nested requests onto their parent's row.
    const ownerOf = (source: AssertInput["source"]) =>
      Effect.map(Interaction.Current, (current) =>
        source?.type === "tool" && source.id === current?.id ? current : undefined,
      )

    const wait = (
      value: Request,
      owner: Interaction.Call | undefined,
      input: AssertInput,
      aliases?: PermissionPolicy.EvaluateOptions["aliases"],
    ) =>
      Effect.uninterruptibleMask((restore) =>
        Effect.gen(function* () {
          const item = yield* create(value, input.agent, input.save, aliases, owner).pipe(Effect.orDie)
          if (owner) owner.waiting = { kind: "permission", request: value }
          return yield* restore(Deferred.await(item.deferred)).pipe(Effect.ensuring(stop(item)))
        }),
      )

    const assert = Effect.fn("Permission.assert")((input: AssertInput, assertOptions?: AssertOptions) =>
      Effect.gen(function* () {
        // A running step still borrows this Location after reload. Only creating a prompt needs an open Location.
        const result = yield* evaluateInput(input, assertOptions)
        if (result.effect === "deny") return yield* blocked(input, result)
        if (result.effect === "allow") return
        const value = request(input, result)
        const current = yield* ownerOf(input.source)
        // A one-time reply never authorizes a different invocation or a changed resource, policy prompt or diff.
        if (
          current?.approved &&
          isDeepStrictEqual(
            withoutUndefined({ ...value, id: current.approved.id }),
            withoutUndefined({ ...current.approved }),
          )
        ) {
          current.approved = undefined
          return
        }
        return yield* wait(value, current, input, result.aliases).pipe(
          // Raise defects so tool mapError handlers can't turn a stop into a regular tool result.
          // SessionModelRequest recovers them. Corrections stay typed so the model gets the feedback.
          Effect.catchTag(["Permission.DeclinedError", "Permission.CancelledError"], Effect.die),
        )
      }),
    )

    const restore = Effect.fn("Permission.restore")(function* (value: Request, agent: Agent.ID) {
      const aliases = yield* resolveAliases(value)
      const rules = ManagedPolicy.statements(yield* config.entries())
      const denied = ManagedPolicy.saveDenied(rules, value, { ...options, aliases })
      const current = yield* ownerOf(value.source)
      return yield* wait(denied ? { ...value, save: undefined } : value, current, { ...value, agent }, aliases)
    })

    const assertNotDenied = Effect.fn("Permission.assertNotDenied")(function* (
      input: AssertInput,
      assertOptions?: AssertOptions,
    ) {
      const result = yield* evaluateInput(input, assertOptions)
      if (result.effect !== "deny") return
      return yield* blocked(input, result)
    })

    const allows = Effect.fn("Permission.allows")(function* (input: AssertInput, assertOptions?: AssertOptions) {
      return (yield* evaluateInput(input, assertOptions)).effect === "allow"
    })

    const reply = Effect.fn("Permission.reply")((input: ReplyInput) =>
      Effect.uninterruptible(
        Effect.gen(function* () {
          const existing = pending.get(input.requestID)
          if (!existing || !claim(existing)) return yield* new NotFoundError({ requestID: input.requestID })
          yield* announce(existing, input.reply)

          if (input.reply === "reject") {
            // Feedback applies to the whole batch, so parallel asks don't end the step.
            const declined = () =>
              input.message ? new CorrectedError({ feedback: input.message }) : new DeclinedError()
            yield* Deferred.fail(existing.deferred, declined())
            // Only requests from the same message form a batch; sourceless requests are unrelated.
            const messageID = existing.request.source?.messageID
            if (messageID === undefined) return
            for (const item of pending.values()) {
              if (item.request.sessionID !== existing.request.sessionID) continue
              if (item.request.source?.messageID !== messageID) continue
              if (!claim(item)) continue
              yield* announce(item, "reject")
              yield* Deferred.fail(item.deferred, declined())
            }
            return
          }

          // The reply is out, so a failure to save it must not leave the tool waiting.
          if (input.reply === "always" && existing.request.save?.length) {
            yield* saved
              .add({
                projectID: location.project.id,
                action: existing.request.action,
                resources: existing.request.save,
              })
              .pipe(Effect.onError(() => Deferred.succeed(existing.deferred, undefined)))
          }
          yield* Deferred.succeed(existing.deferred, undefined)
          if (input.reply !== "always" || !existing.request.save?.length) return

          for (const item of pending.values()) {
            if (item.request.metadata?.required === true) continue
            const result = yield* evaluateInput(
              { ...item.request, save: item.save, agent: item.agent },
              undefined,
              item.aliases,
            ).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.undefined))
            // Evaluating takes time, in which it may have been settled.
            if (result?.effect !== "allow" || !claim(item)) continue
            yield* announce(item, "always")
            yield* Deferred.succeed(item.deferred, undefined)
          }
        }),
      ),
    )

    const list = Effect.fn("Permission.list")(function* () {
      return Array.from(pending.values(), (item) => item.request)
    })

    const get = Effect.fn("Permission.get")(function* (id: ID) {
      return pending.get(id)?.request
    })

    const forSession = Effect.fn("Permission.forSession")(function* (sessionID: SessionSchema.ID) {
      return Array.from(pending.values(), (item) => item.request).filter((request) => request.sessionID === sessionID)
    })

    // Standalone asks have no awaiting fiber, so a Session delete must reject them at the owner.
    yield* bus.subscribe(SessionEvent.Deleted).pipe(
      Stream.runForEach((event) =>
        InteractionSettlement.settle({ sessionID: event.data.sessionID, permission: { forSession, reply } }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )

    return Service.of({ ask, assert, restore, assertNotDenied, allows, reply, get, forSession, list, nested, close })
  }),
)

const URI_SCHEME = /^[A-Za-z][A-Za-z0-9+.-]*:\/\//

function exactAliases(aliases: Aliases): NonNullable<PermissionPolicy.EvaluateOptions["aliases"]> {
  return (resource) => {
    if (!Object.hasOwn(aliases, resource)) return []
    return aliases[resource] ?? []
  }
}

// Fallback for direct read/edit callers that do not pass explicit target aliases: match FileAccess.resolve's lexical
// absolute formatting without changing the relative resources stored on permission requests.
function pathAliases(rules: path.PlatformPath, directory: AbsolutePath, crossEnvironment: boolean) {
  return (resource: string): readonly string[] => {
    if (
      !resource ||
      PermissionPolicy.isUniversalPattern(resource) ||
      URI_SCHEME.test(resource) ||
      rules.isAbsolute(resource) ||
      (rules.sep === "\\" && rules.parse(resource).root.length === 2)
    )
      return []
    if (
      crossEnvironment &&
      (EnvironmentPath.parse(resource) !== undefined || PermissionPolicy.isWindowsEnvironmentResource(resource))
    )
      return []
    const resolved = rules.resolve(directory, resource)
    const formatted = rules === path.win32 ? resolved.replaceAll("\\", "/") : resolved
    return formatted === resource ? [] : [formatted]
  }
}

// Tools copy optional inputs straight into metadata, nested objects included; undefined values are not JSON
// and would fail the HttpApi response encoder when clients list pending requests.
function withoutUndefined(record: Record<string, unknown>): Record<string, unknown> {
  return Object.fromEntries(
    Object.entries(record)
      .filter(([, value]) => value !== undefined)
      .map(([key, value]) => [key, isRecord(value) ? withoutUndefined(value) : value]),
  )
}

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [
    Bus.node,
    Config.node,
    Environment.node,
    Flag.node,
    Location.node,
    Machines.node,
    Agent.node,
    SessionStore.node,
    PermissionSaved.node,
    PluginHooks.node,
  ],
})

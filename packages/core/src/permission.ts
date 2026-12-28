export * as Permission from "./permission.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import { isRecord } from "@opencode/util/record"
import path from "node:path"
import { Context, Deferred, Effect, Layer, Option, Schema, Scope, Stream } from "effect"
import { Permission } from "@opencode/schema/permission"
import type { Tool } from "@opencode/schema/tool"
import { Bus } from "./bus.js"
import { Config } from "./config.js"
import { Environment } from "./environment/index.js"
import { EnvironmentPath } from "./environment/path.js"
import { Flag } from "./flag.js"
import { Form } from "./form.js"
import { Location } from "./location.js"
import { Machines } from "./machine/machines.js"
import { ManagedPolicy } from "./managed-policy.js"
import { Agent } from "./agent.js"
import type { AbsolutePath } from "./schema.js"
import { SessionErrors } from "./session/error.js"
import { SessionEvent } from "./session/event.js"
import { InteractionSettlement } from "./session/interaction-settlement.js"
import { SessionSchema } from "./session/schema.js"
import { SessionStore } from "./session/store.js"
import { PermissionEdit } from "./permission/edit.js"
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

export interface AssertInput extends Omit<Request, "id" | "message" | "experimental"> {
  readonly id?: ID
  readonly agent?: Agent.ID
}

export interface EditableInput extends AssertInput {
  readonly fields: ReadonlyArray<Form.Field>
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
  readonly answer?: Form.Answer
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

export class InvalidReplyError extends Schema.TaggedError<InvalidReplyError>()("Permission.InvalidReplyError", {
  requestID: ID,
  message: Schema.String,
}) {}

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

/** The call a request shows on. A provider may repeat a call ID in another message, so the ID alone names no one call. */
export type Row = Pick<Tool.Context, "messageID" | "id">

export interface PreviewInput {
  readonly sessionID: SessionSchema.ID
  readonly agent?: Agent.ID
  readonly action: string
  /** Every use of the action when left out. */
  readonly resources?: ReadonlyArray<string>
}

/**
 * `granted`: asks now, and a scoped grant settles it. `allowed`: needs no grant. `asks`: a policy makes it ask whatever
 * is granted. `denied`: fails whatever is granted.
 */
export type Preview = "granted" | "allowed" | "asks" | "denied"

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
  /** Returns the full validated answer only when the user changed a value before allowing once. */
  readonly assertEditable: (
    input: EditableInput,
    options?: AssertOptions,
  ) => Effect.Effect<Form.Answer | undefined, Error | SessionErrors.NotFoundError>
  /** Fails only when the rules deny the request; never asks the user. */
  readonly assertNotDenied: (
    input: AssertInput,
    options?: AssertOptions,
  ) => Effect.Effect<void, BlockedError | SessionErrors.NotFoundError>
  /** True only when the rules already allow the request; never asks the user. */
  readonly allows: (input: AssertInput, options?: AssertOptions) => Effect.Effect<boolean, SessionErrors.NotFoundError>
  readonly reply: (input: ReplyInput) => Effect.Effect<void, NotFoundError | InvalidReplyError>
  readonly get: (id: ID) => Effect.Effect<Request | undefined>
  readonly forSession: (sessionID: SessionSchema.ID) => Effect.Effect<ReadonlyArray<Request>>
  readonly list: () => Effect.Effect<ReadonlyArray<Request>>
  /**
   * Marks `call` as made by `parent`, such as a call inside a Code Mode program. It has an ID of its own but no row,
   * so until the scope closes, requests naming it as their source show on `parent`'s row.
   */
  readonly nested: (call: Tool.CallID, parent: Tool.CallID) => Effect.Effect<void, never, Scope.Scope>
  /**
   * Gives `call` rules of its own until the scope closes. Like saved approvals, they only settle requests that would
   * otherwise ask. They reach no other call, not even one `call` makes or the one that made it.
   */
  readonly scopedGrants: (call: Row, rules: Permission.Ruleset) => Effect.Effect<void, never, Scope.Scope>
  /** What `scopedGrants` would change for a use of `action`, from the rules and policies alone: hooks are not asked. */
  readonly preview: (input: PreviewInput) => Effect.Effect<Preview, SessionErrors.NotFoundError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Permission") {}

interface Pending {
  readonly request: Request
  readonly agent?: Agent.ID
  readonly save?: readonly string[]
  readonly aliases?: PermissionPolicy.EvaluateOptions["aliases"]
  readonly deferred: Deferred.Deferred<Form.Answer | undefined, DeclinedError | CancelledError | CorrectedError>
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
    const grants = new Map<string, Permission.Ruleset>()
    let closed = false

    const close = Effect.gen(function* () {
      closed = true
      yield* Effect.forEach(Array.from(pending.values()), (item) =>
        bus
          .publish(Permission.Event.Replied, {
            sessionID: item.request.sessionID,
            requestID: item.request.id,
            reply: "reject",
          })
          .pipe(Effect.ensuring(Deferred.fail(item.deferred, new CancelledError()))),
      )
      pending.clear()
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
      return PermissionPolicy.fromRules(agent?.permissions ?? missingAgentPermissions, session.permissions ?? [])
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

    function grantKey(source: NonNullable<AssertInput["source"]>) {
      return JSON.stringify([source.messageID, source.id])
    }

    const scopedGrants: Interface["scopedGrants"] = (call, rules) =>
      Effect.acquireRelease(
        Effect.sync(() => {
          const scope = { key: grantKey({ type: "tool", ...call }), rules: rules.slice() }
          grants.set(scope.key, scope.rules)
          return scope
        }),
        // A call resumed in this process may have opened its own scope before the suspended one closes.
        (scope) =>
          Effect.sync(() => {
            if (grants.get(scope.key) === scope.rules) grants.delete(scope.key)
          }),
      ).pipe(Effect.asVoid)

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
      const base = yield* configured(input.sessionID, input.agent)
      if (PermissionPolicy.evaluateAll(base, input.action, input.resources, evaluationOptions) === "deny")
        return { effect: "deny" as const, policy: base }
      const policy = ManagedPolicy.toolPolicy(statements, input, evaluationOptions)
      if (policy?.effect === "deny") return { effect: "deny" as const, message: policy.message, policy: base }
      const saveDenied = ManagedPolicy.saveDenied(statements, input, evaluationOptions)
      const granted = (input.source && grants.get(grantKey(input.source))) ?? []
      const effective = saveDenied
        ? base
        : PermissionPolicy.fallback(
            base,
            PermissionPolicy.fallback(yield* savedPolicy(), PermissionPolicy.fromRules(granted)),
          )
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
      if (
        (effect === "ask" || input.resources.length > 0) &&
        PermissionPolicy.evaluateAll(settled, input.action, input.resources, evaluationOptions) === "allow"
      )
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
      fields: ReadonlyArray<Form.Field> = [],
      editEnabled = false,
    ): Request {
      const editable =
        editEnabled && fields.length > 0 && Schema.is(Form.Fields)(fields) && Form.validateFields(fields) === undefined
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
        ...(editable && { experimental: { edit: { fields } } }),
      }
    }

    const create = (
      request: Request,
      agent?: Agent.ID,
      save?: readonly string[],
      aliases?: PermissionPolicy.EvaluateOptions["aliases"],
    ) =>
      Effect.uninterruptible(
        Effect.gen(function* () {
          const deferred = yield* Deferred.make<
            Form.Answer | undefined,
            DeclinedError | CancelledError | CorrectedError
          >()
          const item = { request, agent, save, aliases, deferred }
          if (closed) {
            yield* Deferred.fail(deferred, new CancelledError())
            return item
          }
          if (pending.has(request.id)) return yield* new AlreadyExistsError({ requestID: request.id })
          pending.set(request.id, item)
          yield* bus
            .publish(Permission.Event.Asked, request)
            .pipe(Effect.onError(() => Effect.sync(() => pending.delete(request.id))))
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

    const check = Effect.fn("Permission.assert")(
      (input: AssertInput, fields: ReadonlyArray<Form.Field>, assertOptions?: AssertOptions) =>
        Effect.gen(function* () {
          // A running step still borrows this Location after reload. Only creating a prompt needs an open Location.
          const result = yield* evaluateInput(input, assertOptions)
          const editEnabled = fields.length > 0 && (yield* flags.enabled("permission_edit"))
          return yield* Effect.uninterruptibleMask((restore) =>
            Effect.gen(function* () {
              if (result.effect === "deny") return yield* blocked(input, result)
              if (result.effect === "allow") return
              const item = yield* create(
                request(input, result, fields, editEnabled),
                input.agent,
                input.save,
                result.aliases,
              ).pipe(
                // Internal callers never supply a request ID, so a duplicate is a defect here, not caller input.
                Effect.catchTag("Permission.AlreadyExistsError", (error) => Effect.die(error)),
              )
              return yield* restore(Deferred.await(item.deferred)).pipe(
                // Raise defects so tool mapError handlers can't turn a stop into a regular tool result.
                // SessionModelRequest recovers them. Corrections stay typed so the model gets the feedback.
                Effect.catchTag(["Permission.DeclinedError", "Permission.CancelledError"], Effect.die),
                Effect.ensuring(
                  Effect.sync(() => {
                    pending.delete(item.request.id)
                  }),
                ),
              )
            }),
          )
        }),
    )

    const assert = (input: AssertInput, options?: AssertOptions) => Effect.asVoid(check(input, [], options))
    const assertEditable = (input: EditableInput, options?: AssertOptions) => check(input, input.fields, options)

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

    const preview = Effect.fn("Permission.preview")(function* (input: PreviewInput) {
      const decide = (policy: PermissionPolicy.Policy): Permission.Effect => {
        if (input.resources !== undefined)
          return PermissionPolicy.evaluateAll(policy, input.action, input.resources, options)
        const effects = PermissionPolicy.reachableEffects(policy, input.action)
        if (effects.has("ask")) return "ask"
        return effects.has("allow") ? "allow" : "deny"
      }
      const request = { action: input.action, resources: input.resources ?? ["*"] }
      const statements = ManagedPolicy.statements(yield* config.entries())
      const base = yield* configured(input.sessionID, input.agent)
      if (decide(base) === "deny") return "denied"
      const policy = ManagedPolicy.toolPolicy(statements, request, options)
      if (policy) return policy.effect === "deny" ? "denied" : "asks"
      if (ManagedPolicy.saveDenied(statements, request, options)) return decide(base) === "allow" ? "allowed" : "asks"
      return decide(PermissionPolicy.fallback(base, yield* savedPolicy())) === "allow" ? "allowed" : "granted"
    })

    const validate = Effect.fnUntraced(function* (request: Request, input: ReplyInput) {
      if (input.answer === undefined) return
      const invalid = (message: string) => new InvalidReplyError({ requestID: request.id, message })
      if (input.reply !== "once") return yield* invalid("Edited arguments can only be allowed once")
      const edit = request.experimental?.edit
      if (!edit) return yield* invalid("This permission request is not editable")
      const error = Form.validateAnswer(edit.fields, input.answer)
      if (error !== undefined) return yield* invalid(error)
      if (Object.keys(PermissionEdit.changed(edit.fields, input.answer)).length > 0) return input.answer
    })

    const reply = Effect.fn("Permission.reply")((input: ReplyInput) =>
      Effect.uninterruptible(
        Effect.gen(function* () {
          const existing = pending.get(input.requestID)
          if (!existing) return yield* new NotFoundError({ requestID: input.requestID })
          const answer = yield* validate(existing.request, input)
          yield* bus.publish(Permission.Event.Replied, {
            sessionID: existing.request.sessionID,
            requestID: existing.request.id,
            reply: input.reply,
          })

          if (input.reply === "reject") {
            yield* Deferred.fail(
              existing.deferred,
              input.message ? new CorrectedError({ feedback: input.message }) : new DeclinedError(),
            )
            pending.delete(input.requestID)
            for (const [id, item] of pending) {
              if (item.request.sessionID !== existing.request.sessionID) continue
              if (item.request.source?.messageID !== existing.request.source?.messageID) continue
              yield* bus.publish(Permission.Event.Replied, {
                sessionID: item.request.sessionID,
                requestID: item.request.id,
                reply: "reject",
              })
              // Feedback applies to the whole batch, so parallel asks don't end the step.
              yield* Deferred.fail(
                item.deferred,
                input.message ? new CorrectedError({ feedback: input.message }) : new DeclinedError(),
              )
              pending.delete(id)
            }
            return
          }

          if (input.reply === "always" && existing.request.save?.length) {
            yield* saved.add({
              projectID: location.project.id,
              action: existing.request.action,
              resources: existing.request.save,
            })
          }
          yield* Deferred.succeed(existing.deferred, answer)
          pending.delete(input.requestID)
          if (input.reply !== "always" || !existing.request.save?.length) return

          for (const [id, item] of pending) {
            if (item.request.metadata?.required === true) continue
            const result = yield* evaluateInput(
              { ...item.request, save: item.save, agent: item.agent },
              undefined,
              item.aliases,
            ).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.undefined))
            if (result?.effect !== "allow") continue
            yield* bus.publish(Permission.Event.Replied, {
              sessionID: item.request.sessionID,
              requestID: item.request.id,
              reply: "always",
            })
            yield* Deferred.succeed(item.deferred, undefined)
            pending.delete(id)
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

    return Service.of({
      ask,
      assert,
      assertEditable,
      assertNotDenied,
      allows,
      reply,
      get,
      forSession,
      list,
      nested,
      scopedGrants,
      preview,
      close,
    })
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

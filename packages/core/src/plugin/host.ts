export * as PluginHost from "./host.js"

import { Plugin } from "@opencode/plugin/effect"
import type { IntegrationMethodRegistration } from "@opencode/plugin/effect/integration"
import { EventManifest } from "@opencode/schema/event-manifest"
import type { Event } from "@opencode/schema/event"
import { ServerConfig } from "@opencode/schema/mcp"
import { App } from "../app.js"
import { Clock, Effect, Schema, Stream } from "effect"
import { Agent } from "../agent.js"
import { Artifact } from "../artifact.js"
import { AISDK } from "../aisdk.js"
import { Automation } from "../automation.js"
import { Command } from "../command.js"
import { Credential } from "../credential.js"
import { Environment } from "../environment/index.js"
import { Form } from "../form.js"
import { Bus } from "../bus.js"
import { Integration } from "../integration.js"
import { IntegrationConnection } from "../integration/connection.js"
import { KV } from "../kv.js"
import { Location } from "../location.js"
import { LocationServiceMap } from "../location-service-map.js"
import { Model } from "../model.js"
import { Mcp } from "../mcp/index.js"
import { Session } from "../session.js"
import { InstructionEntry } from "../session/instruction-entry.js"
import { PersistentPty } from "../persistent-pty.js"
import { Provider } from "../provider.js"
import { PushList } from "../push/list.js"
import { PushSender } from "../push/sender.js"
import { Reference } from "../reference.js"
import { Rpc } from "../rpc.js"
import { AbsolutePath, type DeepMutable } from "../schema.js"
import { Skill } from "../skill.js"
import { Tool } from "../tool.js"
import { Workspace } from "../workspace.js"
import { Vcs } from "../vcs.js"
import { WebSearch } from "../websearch.js"
import { Worktree } from "../worktree.js"
import { WorktreeStrategies } from "../worktree/strategies.js"
import { Generate } from "../generate.js"
import { Permission } from "../permission.js"
import { PluginHooks } from "./hooks.js"
import type { Interface } from "../plugin.js"
import { LayerNode } from "@opencode/util/effect/layer-node"

const mutable = <T>(value: T) => value as DeepMutable<T>
type RpcEvent = Event.Payload & {
  readonly type: `rpc.${string}`
  readonly location: Location.Ref
  readonly data: Readonly<Record<string, unknown>>
}
const isRpcType = (type: string): type is RpcEvent["type"] => type.startsWith("rpc.")
const isRpcEvent = (event: Event.Payload): event is RpcEvent => isRpcType(event.type)
const isPublicEvent = (event: Event.Payload): event is EventManifest.ServerEvent | RpcEvent =>
  EventManifest.isServer(event) || isRpcEvent(event)
const emptyOptions: Plugin.Context["options"] = Object.freeze({})

function freezeNamespaces(value: object) {
  Object.freeze(value)
  Object.values(value).forEach((entry) => {
    if (entry && typeof entry === "object" && Object.getPrototypeOf(entry) === Object.prototype) {
      freezeNamespaces(entry)
    }
  })
}

function subscribeEvents(bus: Bus.Interface, pluginID: string, input?: { readonly types?: ReadonlyArray<string> }) {
  if (!input?.types?.length) return bus.subscribe().pipe(Stream.filter(isPublicEvent))
  const unknown = new Array<string>()
  const [first, ...rest] = input.types.flatMap((type) => {
    if (isRpcType(type)) return [Rpc.eventDefinition(type)]
    const definition = EventManifest.Server.get(type)
    if (!definition) unknown.push(type)
    return definition ? [definition] : []
  })
  const events = first ? bus.subscribe([first, ...rest]) : Stream.never
  if (unknown.length === 0) return events
  return Stream.unwrap(
    Effect.logWarning("ignoring unknown event types", { pluginID, types: unknown }).pipe(Effect.as(events)),
  )
}

export const makeFactory = Effect.fn("PluginHost.makeFactory")(function* (plugin: Pick<Interface, "list">) {
  const app = yield* App.Service
  const agents = yield* Agent.Service
  const artifacts = yield* Artifact.Service
  const automations = yield* Automation.Service
  const aisdk = yield* AISDK.Service
  const providers = yield* Provider.Service
  const models = yield* Model.Service
  const commands = yield* Command.Service
  const bus = yield* Bus.Service
  const integration = yield* Integration.Service
  const kv = yield* KV.Service
  const mcp = yield* Mcp.Service
  const environment = yield* Environment.Service
  const forms = yield* Form.Service
  const location = yield* Location.Service
  const reference = yield* Reference.Service
  const rpc = yield* Rpc.Service
  const skill = yield* Skill.Service
  const tools = yield* Tool.Service
  const vcs = yield* Vcs.Service
  const websearch = yield* WebSearch.Service
  const generate = yield* Generate.Service
  const generateText = (input: Generate.TextInput) => generate.text(input).pipe(Effect.map((text) => ({ text })))
  const permission = yield* Permission.Service
  const hooks = yield* PluginHooks.Service
  const pushList = yield* PushList.Service
  const pushSender = yield* PushSender.Service
  const sessions = yield* Session.Service
  const instructionEntries = yield* InstructionEntry.Service
  const persistentPty = yield* PersistentPty.Service
  const locations = yield* LocationServiceMap.Service
  const worktrees = yield* Worktree.Service
  const worktreeStrategies = yield* WorktreeStrategies.Service
  const currentWorktreeStrategies = environment.local ? worktreeStrategies : undefined
  const locationInfo = (current: Location.Interface) =>
    new Location.Info({
      directory: current.directory,
      workspaceID: current.workspaceID,
      project: current.project,
    })
  const currentLocation = Object.freeze(locationInfo(location))
  const locationRef = (input?: { readonly location?: { readonly directory?: string; readonly workspace?: string } }) =>
    input?.location === undefined
      ? undefined
      : Location.Ref.make({
          directory: AbsolutePath.make(input.location.directory ?? location.directory),
          workspaceID:
            input.location.workspace === undefined ? location.workspaceID : Workspace.ID.make(input.location.workspace),
        })
  const isCurrentLocation = (ref: Location.Ref) =>
    ref.directory === location.directory && ref.workspaceID === location.workspaceID
  const response = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
    effect.pipe(Effect.map((data) => ({ location: currentLocation, data })))
  const atLocation = <A, E, R>(ref: Location.Ref, effect: Effect.Effect<A, E, R>) =>
    Effect.gen(function* () {
      const current = yield* Location.Service
      return { location: locationInfo(current), data: yield* effect }
    }).pipe(Effect.provide(locations.get(ref)))

  const sessionPermission = (input: Parameters<Plugin.Context["permission"]["get"]>[0]) =>
    permission
      .get(input.requestID)
      .pipe(
        Effect.flatMap((request) =>
          request?.sessionID === input.sessionID
            ? Effect.succeed(request)
            : Effect.fail(new Error(`Permission request not found: ${input.requestID}`)),
        ),
      )

  // Forms live in the Location that owns their Session, like the HTTP routes resolve them.
  const sessionForms = <A, E, R>(sessionID: string, use: (forms: Form.Interface) => Effect.Effect<A, E, R>) =>
    Schema.decodeUnknownEffect(Session.ID)(sessionID).pipe(
      Effect.flatMap(sessions.get),
      Effect.flatMap((session) =>
        isCurrentLocation(session.location)
          ? use(forms)
          : Effect.flatMap(Form.Service, use).pipe(Effect.provide(locations.get(session.location))),
      ),
    )
  const ownedForm = (forms: Form.Interface, sessionID: string, formID: Form.ID) =>
    forms
      .get(formID)
      .pipe(
        Effect.flatMap((info) =>
          info.sessionID === sessionID ? Effect.succeed(info) : Effect.fail(new Form.NotFoundError({ id: formID })),
        ),
      )

  const decodeWorktree = Schema.decodeUnknownEffect(Worktree.Info)
  const decodeWorktrees = Schema.decodeUnknownEffect(Schema.Array(Worktree.ListEntry))

  const listAgents = Effect.fn("PluginHost.listAgents")((ref: Location.Ref) =>
    atLocation(
      ref,
      Effect.flatMap(Agent.Service, (agents) => agents.list()),
    ).pipe(Effect.orDie),
  )

  const rpcDomain: Plugin.Context["rpc"] = Object.freeze(
    Object.assign(
      ((definition: Parameters<Rpc.Interface["client"]>[0]) => rpc.client(definition)) as Rpc.Interface["client"],
      { register: rpc.register },
    ),
  )

  // Keep the instance graph's inferred types independent of Session handles.
  const baseContext: Omit<Plugin.Context, "event" | "storage"> = {
    app,
    location: currentLocation,
    options: emptyOptions,
    rpc: rpcDomain,
    agent: {
      get: (input) => {
        const ref = locationRef(input)
        const output =
          ref && !isCurrentLocation(ref)
            ? listAgents(ref).pipe(
                Effect.map((result) => ({
                  ...result,
                  data: result.data.find((agent) => agent.id === input.agentID),
                })),
              )
            : response(agents.get(input.agentID))
        return output.pipe(
          Effect.flatMap((result) =>
            result.data
              ? Effect.succeed({ ...result, data: result.data })
              : Effect.fail(new Error(`Agent not found: ${input.agentID}`)),
          ),
        )
      },
      list: (input) => {
        const ref = locationRef(input)
        if (ref && !isCurrentLocation(ref)) return listAgents(ref)
        return response(agents.list())
      },
      reload: agents.reload,
      transform: (callback) =>
        agents.transform((editor) => {
          callback({
            list: editor.list,
            get: (id) => editor.get(Agent.ID.make(id)),
            default: (id) => editor.default(id === undefined ? undefined : Agent.ID.make(id)),
            update: (id, update) => editor.update(Agent.ID.make(id), update),
            remove: (id) => editor.remove(Agent.ID.make(id)),
          })
        }),
    },
    aisdk: {
      hook: (name, callback, options) => {
        if (name === "sdk") {
          return aisdk.hook.sdk((event) => {
            if (options?.providerID !== undefined && options.providerID !== event.model.providerID) return Effect.void
            const output = {
              model: mutable(event.model),
              package: event.package,
              options: event.options,
              sdk: event.sdk,
            }
            // oxlint-disable-next-line no-restricted-globals -- The generic hook callback remains a union after narrowing by hook name.
            return Reflect.apply(callback, undefined, [output]).pipe(
              Effect.tap(() => Effect.sync(() => (event.sdk = output.sdk))),
            )
          })
        }
        return aisdk.hook.language((event) => {
          if (options?.providerID !== undefined && options.providerID !== event.model.providerID) return Effect.void
          const output = {
            model: mutable(event.model),
            options: event.options,
            sdk: event.sdk,
            language: event.language,
          }
          // oxlint-disable-next-line no-restricted-globals -- The generic hook callback remains a union after narrowing by hook name.
          return Reflect.apply(callback, undefined, [output]).pipe(
            Effect.tap(() => Effect.sync(() => (event.language = output.language))),
          )
        })
      },
    },
    provider: {
      list: () => response(providers.available()),
      get: (input) =>
        providers
          .get(Provider.ID.make(input.providerID))
          .pipe(
            Effect.flatMap((provider) =>
              provider === undefined
                ? Effect.fail(new Error(`Provider not found: ${input.providerID}`))
                : response(Effect.succeed(provider)),
            ),
          ),
      reload: providers.reload,
      transform: (callback) =>
        providers.transform((editor) => {
          callback({
            list: editor.list,
            get: (id) => editor.get(Provider.ID.make(id)),
            add: (definition) =>
              editor.add({
                ...definition,
                sourceConnection: definition.sourceConnection && connectionInfo(definition.sourceConnection),
              }),
            update: (id, update) => editor.update(Provider.ID.make(id), update),
            remove: (id) => editor.remove(Provider.ID.make(id)),
            models: {
              set: (id, models) => editor.models.set(Provider.ID.make(id), models),
              update: (providerID, modelID, update) =>
                editor.models.update(Provider.ID.make(providerID), Model.ID.make(modelID), update),
              remove: (providerID, modelID) =>
                editor.models.remove(Provider.ID.make(providerID), Model.ID.make(modelID)),
            },
          })
        }),
    },
    model: {
      list: (input) => response(models.available(input?.types)),
      default: () => response(models.default()),
      reload: models.reload,
      transform: (callback) =>
        models.transform((editor) =>
          callback({
            list: (providerID) => editor.list(providerID === undefined ? undefined : Provider.ID.make(providerID)),
            get: (providerID, modelID) => editor.get(Provider.ID.make(providerID), Model.ID.make(modelID)),
            update: (providerID, modelID, update) =>
              editor.update(Provider.ID.make(providerID), Model.ID.make(modelID), update),
            remove: (providerID, modelID) => editor.remove(Provider.ID.make(providerID), Model.ID.make(modelID)),
            default: {
              get: editor.default.get,
              set: (providerID, modelID) => editor.default.set(Provider.ID.make(providerID), Model.ID.make(modelID)),
            },
            provider: {
              list: editor.provider.list,
              get: (id) => editor.provider.get(Provider.ID.make(id)),
            },
          }),
        ),
    },
    command: {
      list: () => response(commands.list()),
      reload: commands.reload,
      transform: commands.transform,
    },
    credential: {
      activate: (input) => integration.connection.activate(input.credentialID),
    },
    experimental: {
      terminal: {
        read: (input) => persistentPty.read(input.sessionID, input.lines),
      },
      generate: {
        text: generateText,
        image: generate.image,
        decisions: generate.decisions,
      },
      artifact: {
        reload: artifacts.reload,
        transform: (callback) =>
          artifacts.transform((editor) => {
            callback({
              add: (definition) =>
                editor.add({
                  id: Artifact.ProviderID.make(definition.id),
                  name: definition.name,
                  capabilities: definition.capabilities,
                  prompt: definition.prompt,
                  create: definition.create,
                  read: definition.read,
                  update: definition.update,
                  delete: definition.delete,
                }),
              remove: (id) => editor.remove(Artifact.ProviderID.make(id)),
              default: {
                get: () => editor.default.get(),
                set: (providerID) =>
                  editor.default.set(providerID === undefined ? undefined : Artifact.ProviderID.make(providerID)),
              },
            })
          }),
      },
      automation: {
        // A plugin has no UI listener to answer an interactive ask, so asks settle unattended, as they do over HTTP.
        // A JavaScript plugin can pass any shape, so validate it against the type-side schema before storing it.
        create: (input) =>
          Schema.decodeUnknownEffect(Schema.toType(Automation.CreateInput))(input).pipe(
            Effect.mapError((error) => new Automation.InvalidError({ reason: error.message })),
            Effect.flatMap((decoded) => automations.create(decoded)),
            Effect.provideService(Permission.Unattended, []),
          ),
        list: (input) => automations.list(input),
        delete: (input) => automations.remove(input.automationID),
      },
      push: {
        hook: (name, callback) => hooks.register("push", name, callback),
        send: Effect.fn(function* (input) {
          const session = yield* sessions.get(input.sessionID)
          if (!(yield* pushList.hasDevices())) return
          const notification = {
            id: input.id,
            type: "plugin" as const,
            sessionID: session.id,
            directory: session.location.directory,
            time: yield* Clock.currentTimeMillis,
            title: input.title ?? (session.title || "OpenCode"),
            body: input.body,
            data: {},
            attention: input.attention ?? false,
          }
          const event = yield* hooks.trigger("push", "send", { ...notification, skip: false })
          if (event.skip) return
          // Only these fields are the hook's to change, as for OpenCode's own notifications.
          yield* pushSender.send({
            ...notification,
            title: event.title,
            body: event.body,
            attention: event.attention,
            data: event.data,
          })
        }),
        clear: (ids) => Clock.currentTimeMillis.pipe(Effect.flatMap((time) => pushSender.clear(ids, time))),
      },
    },
    generate: {
      text: generateText,
    },
    integration: {
      list: () => response(integration.list()),
      get: Effect.fn(function* (input) {
        const item = yield* integration.get(Integration.ID.make(input.integrationID))
        if (!item) return yield* Effect.fail(new Error(`Integration not found: ${input.integrationID}`))
        return yield* response(Effect.succeed(item))
      }),
      connect: {
        key: (input) =>
          integration.connection.key({
            integrationID: Integration.ID.make(input.integrationID),
            key: input.key,
            answer: input.answer,
            label: input.label,
          }),
        external: (input) =>
          integration.connection.external({
            integrationID: Integration.ID.make(input.integrationID),
            methodID: Integration.MethodID.make(input.methodID),
            answer: input.answer,
            label: input.label,
          }),
      },
      oauth: {
        connect: (input) =>
          response(
            integration.oauth.connect({
              integrationID: Integration.ID.make(input.integrationID),
              methodID: Integration.MethodID.make(input.methodID),
              answer: input.answer,
              label: input.label,
            }),
          ),
        status: (input) =>
          response(
            integration.oauth.status({
              integrationID: Integration.ID.make(input.integrationID),
              attemptID: Integration.AttemptID.make(input.attemptID),
            }),
          ),
        complete: (input) =>
          integration.oauth.complete({
            integrationID: Integration.ID.make(input.integrationID),
            attemptID: Integration.AttemptID.make(input.attemptID),
            code: input.code,
          }),
        cancel: (input) =>
          integration.oauth.cancel({
            integrationID: Integration.ID.make(input.integrationID),
            attemptID: Integration.AttemptID.make(input.attemptID),
          }),
      },
      command: {
        connect: (input) =>
          response(
            integration.command.connect({
              integrationID: Integration.ID.make(input.integrationID),
              methodID: Integration.MethodID.make(input.methodID),
              label: input.label,
            }),
          ),
        status: (input) =>
          response(
            integration.command.status({
              integrationID: Integration.ID.make(input.integrationID),
              attemptID: Integration.AttemptID.make(input.attemptID),
            }),
          ),
        cancel: (input) =>
          integration.command.cancel({
            integrationID: Integration.ID.make(input.integrationID),
            attemptID: Integration.AttemptID.make(input.attemptID),
          }),
      },
      reload: integration.reload,
      connection: {
        active: (id) => integration.connection.active(Integration.ID.make(id)),
        resolve: (connection) => integration.connection.resolve(connectionInfo(connection)),
        status: (input) =>
          integration.connection.status({
            integrationID: Integration.ID.make(input.integrationID),
            connection: connectionInfo(input.connection),
            status: input.status,
          }),
      },
      transform: (callback) =>
        integration.transform((editor) => {
          callback({
            list: editor.list,
            get: (id) => editor.get(Integration.ID.make(id)),
            update: (id, update) => editor.update(Integration.ID.make(id), update),
            remove: (id) => editor.remove(Integration.ID.make(id)),
            method: {
              list: (id) => editor.method.list(Integration.ID.make(id)),
              update: (input) => editor.method.update(methodImplementation(input)),
              remove: (id, method) =>
                editor.method.remove(Integration.ID.make(id), Schema.decodeUnknownSync(Integration.Method)(method)),
            },
          })
        }),
    },
    mcp: {
      list: (input) => {
        const ref = locationRef(input)
        if (ref && !isCurrentLocation(ref))
          return atLocation(
            ref,
            Effect.flatMap(Mcp.Service, (mcp) => mcp.servers()),
          )
        return response(mcp.servers())
      },
      reload: mcp.reload,
      transform: (callback) =>
        mcp.transform((editor) => {
          callback({
            list: () => editor.list().map(([name, config]) => [name, mutable(config)]),
            get: (name) => mutable(editor.get(name)),
            set: (name, config) => editor.set(name, Schema.decodeUnknownSync(ServerConfig)(config)),
            update: editor.update,
            remove: editor.remove,
          })
        }),
    },
    permission: {
      hook: (name, callback) => hooks.register("permission", name, callback),
      list: (input) => permission.forSession(input.sessionID),
      get: sessionPermission,
      reply: (input) =>
        sessionPermission(input).pipe(
          Effect.andThen(() =>
            permission.reply({ requestID: input.requestID, reply: input.decision, message: input.message }),
          ),
        ),
      // Plain rejections stay defects, as for built-in tools, so they end the step.
      assert: (input) =>
        permission.assert(input).pipe(
          Effect.catchTags({
            "Permission.BlockedError": (error) => Effect.fail(new Tool.Error({ message: error.message, error })),
            "Permission.CorrectedError": (error) => Effect.fail(new Tool.Error({ message: error.feedback, error })),
            "Session.NotFoundError": (error) =>
              Effect.fail(new Tool.Error({ message: `Session not found: ${error.sessionID}`, error })),
          }),
        ),
    },
    plugin: {
      list: () => response(plugin.list()),
    },
    reference: {
      list: () => response(reference.list()),
      reload: reference.reload,
      transform: (callback) =>
        reference.transform((editor) => {
          callback({
            add: (name, source) => editor.add(name, Schema.decodeUnknownSync(Reference.Source)(source)),
            remove: editor.remove,
            list: editor.list,
            get: editor.get,
          })
        }),
    },
    skill: {
      list: () => response(skill.list()),
      reload: skill.reload,
      transform: (callback) =>
        skill.transform((editor) => {
          callback({
            list: () => mutable(editor.list()),
            get: editor.get,
            add: (value) => editor.add(Schema.decodeUnknownSync(Skill.Info)(value)),
            update: editor.update,
            remove: editor.remove,
          })
        }),
    },
    shell: {
      hook: (name, callback) => hooks.register("shell", name, callback),
    },
    tool: {
      transform: tools.transform,
      reload: tools.reload,
      list: tools.list,
      hook: (name, callback) => hooks.register("tool", name, callback),
    },
    vcs: {
      get: () => response(vcs.info()),
      base: () => response(vcs.base()),
      branch: {
        list: (input) => response(vcs.branches({ search: input?.search, limit: input?.limit })),
      },
      status: () => response(vcs.status()),
      diff: (input) => response(vcs.diff(input.mode, { context: input.context, base: input.base })),
      transform: vcs.transform,
      reload: vcs.reload,
    },
    websearch: {
      providers: () => response(websearch.providers()),
      query: (input) =>
        response(
          websearch.query({
            query: input.query,
            providerID: input.providerID === undefined ? undefined : WebSearch.ID.make(input.providerID),
          }),
        ),
      reload: websearch.reload,
      transform: (callback) =>
        websearch.transform((editor) => {
          callback({
            add: (definition) =>
              editor.add({
                id: WebSearch.ID.make(definition.id),
                name: definition.name,
                execute: definition.execute,
              }),
            default: {
              get: editor.default.get,
              set: (selection) =>
                editor.default.set(
                  selection === false || selection === "random" ? selection : WebSearch.ID.make(selection),
                ),
            },
          })
        }),
    },
    worktree: {
      list: worktrees.list,
      create: (input) => worktrees.create(input, currentWorktreeStrategies),
      refresh: (input) => worktrees.refresh(input, currentWorktreeStrategies).pipe(Effect.asVoid),
      remove: (input) => worktrees.remove(input, currentWorktreeStrategies),
      reload: worktreeStrategies.reload,
      transform: (callback) =>
        worktreeStrategies.transform((editor) =>
          callback({
            add: (definition) =>
              editor.add({
                id: Worktree.StrategyID.make(definition.id),
                create: (input) => definition.create(input).pipe(Effect.flatMap(decodeWorktree)),
                remove: (input) => definition.remove(input),
                list: (directory) => definition.list(directory).pipe(Effect.flatMap(decodeWorktrees)),
              }),
          }),
        ),
    },
    session: {
      hook: (name, callback, options) => hooks.register("session", name, callback, options),
      list: sessions.list,
      create: (input) =>
        sessions.create({
          id: input?.id,
          title: input?.title,
          agent: input?.agent,
          model: input?.model,
          metadata: input?.metadata,
          permissions: input?.permissions,
          ...(input?.parentID === undefined
            ? {
                location:
                  input?.location ??
                  Location.Ref.make({ directory: location.directory, workspaceID: location.workspaceID }),
              }
            : { parentID: input.parentID }),
        }),
      get: (input) => sessions.get(input.sessionID),
      remove: (input) => sessions.remove(input.sessionID),
      switchAgent: sessions.switchAgent,
      switchModel: sessions.switchModel,
      prompt: sessions.prompt,
      generate: sessions.generate,
      command: (input) => sessions.command({ ...input, command: input.name }),
      compact: sessions.compact,
      update: Effect.fn(function* (input) {
        yield* sessions.get(input.sessionID)
        if (input.title !== undefined) yield* sessions.rename({ sessionID: input.sessionID, title: input.title })
        if (input.metadata !== undefined)
          yield* sessions.setMetadata({ sessionID: input.sessionID, metadata: input.metadata })
        if (input.permissions !== undefined)
          yield* sessions.setPermissions({ sessionID: input.sessionID, permissions: input.permissions })
        if (input.archived !== undefined)
          yield* (input.archived ? sessions.archive : sessions.unarchive)(input.sessionID)
      }),
      move: sessions.move,
      synthetic: sessions.synthetic,
      interrupt: (input) =>
        sessions
          .interrupt(input.sessionID, { resume: input.resume })
          .pipe(Effect.map((interrupted) => ({ interrupted }))),
      wait: (input) => sessions.wait(input.sessionID),
      context: (input) => sessions.context(input.sessionID),
      form: {
        list: (input) => sessionForms(input.sessionID, (forms) => forms.list({ sessionID: input.sessionID })),
        create: (input) =>
          sessionForms(input.sessionID, (forms) =>
            forms.create({
              id: input.id,
              sessionID: input.sessionID,
              title: input.title,
              metadata: input.metadata,
              fields: input.fields,
            }),
          ),
        get: (input) =>
          sessionForms(input.sessionID, (forms) =>
            ownedForm(forms, input.sessionID, input.formID).pipe(
              Effect.flatMap((info) => forms.state(info.id).pipe(Effect.map((state) => ({ ...info, state })))),
            ),
          ),
        reply: (input) =>
          sessionForms(input.sessionID, (forms) =>
            ownedForm(forms, input.sessionID, input.formID).pipe(
              Effect.andThen(forms.reply({ id: input.formID, answer: input.answer })),
            ),
          ),
        cancel: (input) =>
          sessionForms(input.sessionID, (forms) =>
            ownedForm(forms, input.sessionID, input.formID).pipe(
              Effect.andThen(forms.cancel(input.formID, { message: input.message })),
            ),
          ),
      },
      instructions: {
        entry: {
          list: Effect.fn(function* (input) {
            yield* sessions.get(input.sessionID)
            return yield* instructionEntries.list(input.sessionID)
          }),
          put: Effect.fn(function* (input) {
            const key = yield* Schema.decodeUnknownEffect(InstructionEntry.Key)(input.key)
            yield* sessions.get(input.sessionID)
            yield* instructionEntries.put({ ...input, key })
          }),
          remove: Effect.fn(function* (input) {
            const key = yield* Schema.decodeUnknownEffect(InstructionEntry.Key)(input.key)
            yield* sessions.get(input.sessionID)
            yield* instructionEntries.remove({ ...input, key })
          }),
        },
      },
    },
  }
  Object.entries(baseContext).forEach(([key, entry]) => {
    if (key === "app") return
    if (entry && typeof entry === "object" && Object.getPrototypeOf(entry) === Object.prototype) {
      freezeNamespaces(entry)
    }
  })

  return (pluginID: string): Plugin.Context => ({
    ...baseContext,
    event: Object.freeze({
      // The bus only delivers the requested types, which TypeScript cannot follow through the generic signature.
      subscribe: ((input?: { readonly types?: ReadonlyArray<string> }) =>
        subscribeEvents(bus, pluginID, input)) as Plugin.Context["event"]["subscribe"],
    }),
    storage: storage(kv, pluginID),
  })
})

export const make = Effect.fn("PluginHost.make")(function* (plugin: Pick<Interface, "list">, pluginID: string) {
  return (yield* makeFactory(plugin))(pluginID)
})

export const requirements = LayerNode.group([
  App.node,
  Agent.node,
  Artifact.node,
  AISDK.node,
  Automation.node,
  Provider.node,
  Model.node,
  Command.node,
  Bus.node,
  Integration.node,
  KV.node,
  Mcp.node,
  Environment.node,
  Form.node,
  Location.node,
  Reference.node,
  Rpc.node,
  Skill.node,
  Tool.node,
  Vcs.node,
  WebSearch.node,
  Worktree.node,
  WorktreeStrategies.node,
  Generate.node,
  Permission.node,
  PluginHooks.node,
  Session.node,
  InstructionEntry.node,
  PersistentPty.node,
  LocationServiceMap.node,
  PushList.node,
  PushSender.node,
])

export function storage(kv: KV.Interface, pluginID: string): Plugin.Context["storage"] {
  const namespace = `plugin:${pluginID
    .split("")
    .map((value) => value.charCodeAt(0).toString(16).padStart(4, "0"))
    .join("")}:`
  return {
    get: (key) => kv.get(namespace + key),
    set: (key, value) => kv.set(namespace + key, value),
    remove: (key) => kv.remove(namespace + key),
    scan: (options) =>
      kv
        .scan({
          prefix: namespace + options.prefix,
          after: options.after === undefined ? undefined : namespace + options.after,
          limit: options.limit,
        })
        .pipe(
          Effect.map((result) => {
            const entries = result.entries.map((entry) => ({
              key: entry.key.slice(namespace.length),
              value: entry.value,
            }))
            if (result.next === undefined) return { entries }
            return { entries, next: result.next.slice(namespace.length) }
          }),
        ),
  }
}

function methodImplementation(input: IntegrationMethodRegistration): Integration.Implementation {
  if ("authorize" in input) {
    const refresh = input.refresh
    return {
      integrationID: Integration.ID.make(input.integrationID),
      method: { ...input.method, id: Integration.MethodID.make(input.method.id) },
      authorize: (answer) =>
        input.authorize(answer).pipe(
          Effect.map((authorization) => {
            if (authorization.mode === "auto") {
              return {
                ...authorization,
                callback: authorization.callback.pipe(Effect.map(credential)),
              }
            }
            return {
              ...authorization,
              callback: (code: string) => authorization.callback(code).pipe(Effect.map(credential)),
            }
          }),
        ),
      ...(refresh ? { refresh: (value: Credential.OAuth) => refresh(value).pipe(Effect.map(credential)) } : {}),
      ...(input.revoke ? { revoke: input.revoke } : {}),
      ...(input.label ? { label: input.label } : {}),
    }
  }
  if (input.method.type === "env") {
    return {
      integrationID: Integration.ID.make(input.integrationID),
      method: input.method,
    }
  }
  if (input.method.type === "command") {
    return {
      integrationID: Integration.ID.make(input.integrationID),
      method: { ...input.method, id: Integration.MethodID.make(input.method.id) },
    }
  }
  if (input.method.type === "external") {
    return {
      integrationID: Integration.ID.make(input.integrationID),
      method: { ...input.method, id: Integration.MethodID.make(input.method.id) },
    }
  }
  return {
    integrationID: Integration.ID.make(input.integrationID),
    method: input.method,
  }
}

function connectionInfo(
  connection:
    | (Omit<IntegrationConnection.CredentialInfo, "id"> & { readonly id: string })
    | IntegrationConnection.EnvInfo,
): IntegrationConnection.Info {
  return connection.type === "credential" ? { ...connection, id: Credential.ID.make(connection.id) } : connection
}

function credential(value: Credential.OAuth) {
  return Credential.OAuth.make({ ...value, methodID: Integration.MethodID.make(value.methodID) })
}

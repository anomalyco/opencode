export * as PluginHost from "./host.js"

import { Plugin } from "@opencode/plugin/effect"
import type { AISDKHooks } from "@opencode/plugin/effect/aisdk"
import type { IntegrationMethodRegistration } from "@opencode/plugin/effect/integration"
import { EventManifest } from "@opencode/schema/event-manifest"
import type { Event } from "@opencode/schema/event"
import { ServerConfig } from "@opencode/schema/mcp"
import { App } from "../app.js"
import { Clock, Effect, Option, Schema, Stream } from "effect"
import { Agent } from "../agent.js"
import { Artifact } from "../artifact.js"
import { AISDK } from "../aisdk.js"
import { AutomationLegacy } from "@opencode/schema/automation-legacy"
import { Automation } from "../automation.js"
import { Project } from "../project.js"
import { AutomationLegacyAdapter } from "./automation-legacy.js"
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
import { type Interface, Service } from "./service.js"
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
export const makeFactory = Effect.fn("PluginHost.makeFactory")(function* (plugin: Pick<Interface, "list">) {
  const app = yield* App.Service
  const agents = yield* Agent.Service
  const artifacts = yield* Artifact.Service
  const automations = yield* Automation.Service
  const projects = Option.getOrUndefined(yield* Effect.serviceOption(Project.Service))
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
  const locationInfo = (current: Location.Interface = location) =>
    new Location.Info({
      directory: current.directory,
      workspaceID: current.workspaceID,
      project: current.project,
    })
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
  // Reads a service in the Location the input names, or this plugin's own when it names none.
  const fromLocation = <I, S, A, E>(
    input: Parameters<typeof locationRef>[0],
    service: Effect.Effect<S, never, I>,
    current: S,
    use: (service: S) => Effect.Effect<A, E>,
  ) => {
    const ref = locationRef(input)
    if (!ref || isCurrentLocation(ref))
      return use(current).pipe(Effect.map((data) => ({ location: locationInfo(), data })))
    return Effect.gen(function* () {
      return { location: locationInfo(yield* Location.Service), data: yield* use(yield* service) }
    }).pipe(Effect.provide(locations.get(ref)))
  }

  // Pending permissions live in the Location that owns their Session, like the HTTP routes resolve them.
  // `idle` answers for a Location that isn't loaded instead of booting it, as the HTTP list route does.
  const sessionPermissions = <A, E>(
    sessionID: string,
    use: (permission: Permission.Interface) => Effect.Effect<A, E>,
    idle?: () => A,
  ) =>
    Schema.decodeUnknownEffect(Session.ID)(sessionID).pipe(
      Effect.flatMap(sessions.get),
      Effect.flatMap((session) => {
        if (isCurrentLocation(session.location)) return use(permission)
        const owner = Effect.flatMap(Permission.Service, use).pipe(Effect.provide(locations.get(session.location)))
        if (!idle) return owner
        return Effect.flatMap(locations.has(session.location), (live) => (live ? owner : Effect.sync(idle)))
      }),
    )
  const ownedPermission = (permission: Permission.Interface, sessionID: string, requestID: string) =>
    permission
      .get(Permission.ID.make(requestID))
      .pipe(
        Effect.flatMap((request) =>
          request?.sessionID === sessionID
            ? Effect.succeed(request)
            : Effect.fail(new Error(`Permission request not found: ${requestID}`)),
        ),
      )
  const sessionPermission = (input: Parameters<Plugin.Context["permission"]["get"]>[0]) =>
    sessionPermissions(input.sessionID, (permission) => ownedPermission(permission, input.sessionID, input.requestID))

  // Forms live in the Location that owns their Session, like the HTTP routes resolve them.
  const sessionForms = <A, E>(
    sessionID: string,
    use: (forms: Form.Interface) => Effect.Effect<A, E>,
    unloaded?: () => A,
  ) =>
    Schema.decodeUnknownEffect(Session.ID)(sessionID).pipe(
      Effect.flatMap(sessions.get),
      Effect.flatMap((session) => {
        if (isCurrentLocation(session.location))
          // Plugin callbacks may run outside this Location; its form events must still carry it.
          return use(forms).pipe(Effect.provideService(Location.Service, location))
        const other = Effect.flatMap(Form.Service, use).pipe(Effect.provide(locations.get(session.location)))
        if (!unloaded) return other
        // Forms live in memory, so an unloaded Location has none pending; reading must not boot it.
        return locations
          .has(session.location)
          .pipe(Effect.flatMap((loaded) => (loaded ? other : Effect.succeed(unloaded()))))
      }),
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

  // Keep the instance graph's inferred types independent of Session handles.
  const baseContext: Omit<Plugin.Context, "event" | "storage"> = {
    app,
    location: locationInfo(),
    options: {},
    rpc: Object.assign(rpc.client, { register: rpc.register }),
    agent: {
      get: (input) =>
        fromLocation(input, Agent.Service, agents, (agents) =>
          agents
            .get(input.agentID)
            .pipe(
              Effect.flatMap((agent) =>
                agent === undefined
                  ? Effect.fail(new Error(`Agent not found: ${input.agentID}`))
                  : Effect.succeed(agent),
              ),
            ),
        ),
      list: (input) => fromLocation(input, Agent.Service, agents, (agents) => agents.list()),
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
            return (callback as (input: AISDKHooks["sdk"]) => Effect.Effect<void>)(output).pipe(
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
          return (callback as (input: AISDKHooks["language"]) => Effect.Effect<void>)(output).pipe(
            Effect.tap(() => Effect.sync(() => (event.language = output.language))),
          )
        })
      },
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
      get: (input) => automations.get(input.automationID),
      update: (input) =>
        Schema.decodeUnknownEffect(Schema.toType(Automation.Update))(input).pipe(
          Effect.mapError((error) => new Automation.InvalidError({ reason: error.message })),
          Effect.flatMap((decoded) => automations.update(input.automationID, decoded)),
          Effect.provideService(Permission.Unattended, []),
        ),
      pause: (input) => automations.pause(input.automationID),
      resume: (input) => automations.resume(input.automationID),
      run: (input) => automations.runNow(input.automationID),
      remove: (input) => automations.remove(input.automationID),
    },
    provider: {
      list: (input) => fromLocation(input, Provider.Service, providers, (providers) => providers.available()),
      get: (input) =>
        fromLocation(input, Provider.Service, providers, (providers) =>
          providers
            .get(Provider.ID.make(input.providerID))
            .pipe(
              Effect.flatMap((provider) =>
                provider === undefined
                  ? Effect.fail(new Error(`Provider not found: ${input.providerID}`))
                  : Effect.succeed(provider),
              ),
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
      list: (input) => fromLocation(input, Model.Service, models, (models) => models.available(input?.types)),
      default: (input) => fromLocation(input, Model.Service, models, (models) => models.default()),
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
      list: (input) => fromLocation(input, Command.Service, commands, (commands) => commands.list()),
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
        transcription: generate.transcription,
      },
      artifact: {
        reload: artifacts.reload,
        transform: (callback) =>
          artifacts.transform((editor) => {
            callback({
              add: (definition) => editor.add({ ...definition, id: Artifact.ProviderID.make(definition.id) }),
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
          Schema.decodeUnknownEffect(Schema.toType(AutomationLegacy.CreateInput))(input).pipe(
            Effect.mapError((error) => new Automation.InvalidError({ reason: error.message })),
            Effect.flatMap((decoded) => AutomationLegacyAdapter.create({ automations, sessions, locations }, decoded)),
            Effect.provideService(Permission.Unattended, []),
          ),
        list: (input) => AutomationLegacyAdapter.list({ automations, projects, locations }, input),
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
      list: (input) => fromLocation(input, Integration.Service, integration, (integration) => integration.list()),
      get: (input) =>
        fromLocation(input, Integration.Service, integration, (integration) =>
          integration
            .get(Integration.ID.make(input.integrationID))
            .pipe(
              Effect.flatMap((item) =>
                item === undefined
                  ? Effect.fail(new Error(`Integration not found: ${input.integrationID}`))
                  : Effect.succeed(item),
              ),
            ),
        ),
      connect: {
        key: (input) =>
          fromLocation(input, Integration.Service, integration, (integration) =>
            integration.connection.key({
              integrationID: Integration.ID.make(input.integrationID),
              key: input.key,
              answer: input.answer,
              label: input.label,
            }),
          ).pipe(Effect.asVoid),
        external: (input) =>
          fromLocation(input, Integration.Service, integration, (integration) =>
            integration.connection.external({
              integrationID: Integration.ID.make(input.integrationID),
              methodID: Integration.MethodID.make(input.methodID),
              answer: input.answer,
              label: input.label,
            }),
          ).pipe(Effect.asVoid),
      },
      oauth: {
        connect: (input) =>
          fromLocation(input, Integration.Service, integration, (integration) =>
            integration.oauth.connect({
              integrationID: Integration.ID.make(input.integrationID),
              methodID: Integration.MethodID.make(input.methodID),
              answer: input.answer,
              label: input.label,
            }),
          ),
        status: (input) =>
          fromLocation(input, Integration.Service, integration, (integration) =>
            integration.oauth.status({
              integrationID: Integration.ID.make(input.integrationID),
              attemptID: Integration.AttemptID.make(input.attemptID),
            }),
          ),
        complete: (input) =>
          fromLocation(input, Integration.Service, integration, (integration) =>
            integration.oauth.complete({
              integrationID: Integration.ID.make(input.integrationID),
              attemptID: Integration.AttemptID.make(input.attemptID),
              code: input.code,
            }),
          ).pipe(Effect.asVoid),
        cancel: (input) =>
          fromLocation(input, Integration.Service, integration, (integration) =>
            integration.oauth.cancel({
              integrationID: Integration.ID.make(input.integrationID),
              attemptID: Integration.AttemptID.make(input.attemptID),
            }),
          ).pipe(Effect.asVoid),
      },
      command: {
        connect: (input) =>
          fromLocation(input, Integration.Service, integration, (integration) =>
            integration.command.connect({
              integrationID: Integration.ID.make(input.integrationID),
              methodID: Integration.MethodID.make(input.methodID),
              label: input.label,
            }),
          ),
        status: (input) =>
          fromLocation(input, Integration.Service, integration, (integration) =>
            integration.command.status({
              integrationID: Integration.ID.make(input.integrationID),
              attemptID: Integration.AttemptID.make(input.attemptID),
            }),
          ),
        cancel: (input) =>
          fromLocation(input, Integration.Service, integration, (integration) =>
            integration.command.cancel({
              integrationID: Integration.ID.make(input.integrationID),
              attemptID: Integration.AttemptID.make(input.attemptID),
            }),
          ).pipe(Effect.asVoid),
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
      list: (input) => fromLocation(input, Mcp.Service, mcp, (mcp) => mcp.servers()),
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
      // Pending permissions live in memory, so a Location that isn't loaded has none.
      list: (input) =>
        sessionPermissions(
          input.sessionID,
          (permission) => permission.forSession(input.sessionID),
          () => [],
        ),
      get: sessionPermission,
      reply: (input) =>
        sessionPermissions(input.sessionID, (permission) =>
          ownedPermission(permission, input.sessionID, input.requestID).pipe(
            Effect.andThen(() =>
              permission.reply({ requestID: input.requestID, reply: input.decision, message: input.message }),
            ),
          ),
        ),
      // Plain rejections stay defects, as for built-in tools, so they end the step.
      // Plugins only see `ctx.location.directory`, never a session's `CurrentWorkingDirectory`.
      assert: (input) =>
        permission.assert(input, { directory: location.directory }).pipe(
          Effect.catchTags({
            "Permission.BlockedError": (error) => Effect.fail(new Tool.Error({ message: error.message, error })),
            "Permission.CorrectedError": (error) => Effect.fail(new Tool.Error({ message: error.feedback, error })),
            "Session.NotFoundError": (error) =>
              Effect.fail(new Tool.Error({ message: `Session not found: ${error.sessionID}`, error })),
          }),
        ),
    },
    plugin: {
      list: (input) => fromLocation(input, Service, plugin, (plugin) => plugin.list()),
    },
    reference: {
      list: (input) => fromLocation(input, Reference.Service, reference, (reference) => reference.list()),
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
      list: (input) => fromLocation(input, Skill.Service, skill, (skill) => skill.list()),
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
      get: (input) => fromLocation(input, Vcs.Service, vcs, (vcs) => vcs.info()),
      base: (input) => fromLocation(input, Vcs.Service, vcs, (vcs) => vcs.base()),
      branch: {
        list: (input) =>
          fromLocation(input, Vcs.Service, vcs, (vcs) => vcs.branches({ search: input?.search, limit: input?.limit })),
      },
      status: (input) => fromLocation(input, Vcs.Service, vcs, (vcs) => vcs.status()),
      diff: (input) =>
        fromLocation(input, Vcs.Service, vcs, (vcs) =>
          vcs.diff(input.mode, { context: input.context, base: input.base }),
        ),
      transform: vcs.transform,
      reload: vcs.reload,
    },
    websearch: {
      providers: (input) => fromLocation(input, WebSearch.Service, websearch, (websearch) => websearch.providers()),
      query: (input) =>
        fromLocation(input, WebSearch.Service, websearch, (websearch) =>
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
        list: (input) =>
          sessionForms(
            input.sessionID,
            (forms) => forms.list({ sessionID: input.sessionID }),
            () => [],
          ),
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
  return (pluginID: string): Plugin.Context => ({
    ...baseContext,
    event: {
      // The bus only delivers the requested types, which TypeScript cannot follow through the generic signature.
      subscribe: ((input?: { readonly types?: ReadonlyArray<string> }) => {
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
      }) as Plugin.Context["event"]["subscribe"],
    },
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
  Project.node,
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
  const integrationID = Integration.ID.make(input.integrationID)
  if ("authorize" in input) {
    const refresh = input.refresh
    return {
      integrationID,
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
  if (input.method.type === "command" || input.method.type === "external") {
    return {
      integrationID,
      method: { ...input.method, id: Integration.MethodID.make(input.method.id) },
    } as Integration.CommandImplementation | Integration.ExternalImplementation
  }
  return { integrationID, method: input.method } as Integration.EnvImplementation | Integration.KeyImplementation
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

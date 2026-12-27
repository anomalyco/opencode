import { types } from "node:util"
import { Session } from "@opencode/schema/session"
import { Tool } from "@opencode/schema/tool"
import type { Rpc } from "@opencode/schema/rpc"
import type { OpenCodeEvent } from "@opencode/client"
import type { RpcCallOptions, RpcEventPayload, SelectedEvent, SubscribeOptions } from "@opencode/client/promise/api"
import { Deferred, Effect, Exit, Schema, SchemaAST, Scope, Stream } from "effect"
import type { Context } from "effect"
import { HttpApiEndpoint, HttpApiSchema } from "effect/http-api"
import { define } from "../effect/plugin.js"
import { AssertInput } from "../permission.js"
import type { Plugin } from "./plugin.js"
import type { Info, ToolHooks } from "./tool.js"
import type { RpcDomain, RpcHandlers } from "./rpc.js"

type HostRegistration = { readonly dispose: Effect.Effect<void> }
type Registration = { readonly dispose: () => Promise<void> }
type PromiseContext = Parameters<Plugin["setup"]>[0]
type HostRpc = Parameters<Parameters<typeof define>[0]["effect"]>[0]["rpc"]
type StreamAdapter = <A, E>(
  stream: Stream.Stream<A, E>,
  options?: { readonly signal?: AbortSignal },
) => AsyncIterable<A>

interface CompiledEndpoint {
  readonly decode: ReadonlyArray<(input: unknown) => Effect.Effect<unknown, Schema.SchemaError>>
  readonly encode: (output: unknown) => Effect.Effect<unknown, Schema.SchemaError>
  readonly noContent: boolean
}

const compiledEndpoints = new WeakMap<object, CompiledEndpoint>()
type PreparedEvent =
  | { readonly kind: "frozen"; readonly value: unknown }
  | { readonly kind: "uncacheable"; readonly first?: unknown }
type SharedEventEntry =
  | Exit.Exit<PreparedEvent, Schema.SchemaError>
  | Deferred.Deferred<PreparedEvent, Schema.SchemaError>
type EventEncoder = (event: unknown) => Effect.Effect<unknown, Schema.SchemaError>
// Bus.publish allocates a fresh Event.Payload per publication (matching Bus's own routes WeakMap).
const sharedEventEncoders = new WeakMap<object, EventEncoder>()
const JsonInput = Schema.fromJsonString(Schema.Unknown)
const isMissingSession = Schema.is(
  Schema.Struct({ _tag: Schema.Literal("Session.NotFoundError"), sessionID: Session.ID }),
)

interface HostRpcCallContext {
  readonly error: (type: string, message: string, data?: unknown) => unknown
}

class ReturnedRpcError extends Error {
  constructor(
    readonly type: string,
    message: string,
    readonly data?: unknown,
  ) {
    super(message)
  }
}

const makeStreams = Effect.fn("Plugin.Event.makeStreams")(function* () {
  const context = yield* Effect.context<Scope.Scope>()
  const subscriptions = new Set<() => Promise<IteratorResult<unknown>>>()
  // Async iterators own separate scopes, so close them when the plugin unloads.
  yield* Effect.addFinalizer(() => Effect.promise(() => Promise.all(Array.from(subscriptions, (close) => close()))))

  return (<A, E>(stream: Stream.Stream<A, E>, options?: { readonly signal?: AbortSignal }): AsyncIterable<A> => ({
    [Symbol.asyncIterator]() {
      const iterator = Stream.toAsyncIterableWith(stream, context)[Symbol.asyncIterator]()
      const close = () => {
        subscriptions.delete(close)
        options?.signal?.removeEventListener("abort", abort)
        return iterator.return?.() ?? Promise.resolve({ done: true as const, value: undefined })
      }
      const abort = () => {
        void close()
      }
      subscriptions.add(close)
      options?.signal?.addEventListener("abort", abort, { once: true })
      if (options?.signal?.aborted) abort()
      return {
        next: () =>
          iterator.next().then(
            (result) => (result.done ? close().then(() => result) : result),
            (error: unknown) => close().then(() => Promise.reject(error)),
          ),
        return: close,
      }
    },
  })) satisfies StreamAdapter
})

const rpcFromEffect = Effect.fn("Plugin.Rpc.fromEffect")(function* (host: HostRpc, streams: StreamAdapter) {
  const context = yield* Effect.context<Scope.Scope>()
  const run = Effect.runPromiseWith(context)

  const client = (definition: Rpc.PortableDefinition) => {
    const local = host(definition)
    const subscribe = (
      name: string,
      options?: Pick<RpcCallOptions, "signal">,
    ): AsyncIterable<RpcEventPayload<Rpc.PortableDefinition>> => streams(local.events.subscribe(name), options)
    return Object.assign(
      Object.fromEntries(
        Object.keys(definition.methods).map((name) => [
          name,
          (input: unknown, options?: Pick<RpcCallOptions, "signal">) => {
            // SAFETY: The local client was built from this definition, so every declared key is an Effect method.
            // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
            const method = local[name] as (input: unknown) => Effect.Effect<unknown, unknown>
            return run(method(input), { signal: options?.signal })
          },
        ]),
      ),
      {
        events: {
          subscribe,
          on: (
            name: string,
            handler: (event: RpcEventPayload<Rpc.PortableDefinition>) => Promise<void> | void,
            options?: Pick<RpcCallOptions, "signal">,
          ) => {
            const controller = new AbortController()
            const signal = options?.signal ? AbortSignal.any([controller.signal, options.signal]) : controller.signal
            void (async () => {
              for await (const event of subscribe(name, { signal })) await handler(event)
            })().catch((error: unknown) => run(Effect.logError(error)))
            return () => controller.abort()
          },
        },
      },
    )
  }

  const register = (definition: Rpc.PortableDefinition, handlers: RpcHandlers<Rpc.PortableDefinition>) =>
    run(
      host.register(
        definition,
        // SAFETY: Each entry preserves its definition key; Core restores that method's erased schema and error types.
        // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
        Object.fromEntries(
          Object.entries(handlers).map(([name, handler]) => [
            name,
            (input: unknown, context: HostRpcCallContext) =>
              Effect.tryPromise({
                try: (signal) => {
                  // SAFETY: Promise RPC handlers return Promise values before this adapter erases their concrete types.
                  // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
                  // oxlint-disable-next-line no-restricted-globals -- The portable RPC registry intentionally erases each handler's concrete signature.
                  return Reflect.apply(handler, undefined, [
                    input,
                    {
                      signal,
                      error: (type: string, message: string, data?: unknown) =>
                        new ReturnedRpcError(type, message, data),
                    },
                  ]) as Promise<unknown>
                },
                catch: (error) => hostRpcError(context, error),
              }).pipe(
                Effect.flatMap((result) =>
                  result instanceof ReturnedRpcError
                    ? Effect.fail(hostRpcError(context, result))
                    : Effect.succeed(result),
                ),
              ),
          ]),
        ) as never,
      ),
    ).then((registration) => ({
      dispose: () => run(registration.dispose),
      events: { emit: (...args: Rpc.EventInput<Rpc.PortableDefinition>) => run(registration.events.emit(...args)) },
    }))

  // SAFETY: Client and register implement RpcDomain from the same portable definitions and schema adapters.
  // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
  return Object.assign(client, { register }) as RpcDomain
})

function hostRpcError(context: HostRpcCallContext, error: unknown) {
  if (!(error instanceof ReturnedRpcError)) return error
  return context.error(error.type, error.message, error.data)
}

function compileEndpoint(endpoint: HttpApiEndpoint.Top) {
  const cached = compiledEndpoints.get(endpoint)
  if (cached) return cached
  const payloadSchemas = Array.from(endpoint.payload.values()).flatMap(({ schemas }) => schemas)
  const successSchemas = Array.from(endpoint.success)
  if (payloadSchemas.length > 1 || successSchemas.length > 1) {
    throw new Error(`Unsupported API schema cardinality: ${endpoint.identifier}`)
  }
  const inputs = [
    endpoint.params,
    endpoint.query === undefined ? undefined : Schema.toType(endpoint.query),
    endpoint.headers,
    ...payloadSchemas,
  ].filter((schema): schema is Schema.Top => schema !== undefined) as Array<RuntimeSchema>
  const success = (successSchemas[0] ?? HttpApiSchema.NoContent) as RuntimeSchema
  const noContent = HttpApiSchema.isNoContent(success.ast)
  const type = Schema.toType(success).ast
  const data = SchemaAST.isObjects(success.ast)
    ? success.ast.propertySignatures.find((property) => property.name === "data")
    : undefined
  const output =
    !noContent &&
    SchemaAST.isObjects(type) &&
    type.indexSignatures.length === 0 &&
    type.propertySignatures.length === 1 &&
    type.propertySignatures[0]?.name === "data" &&
    data !== undefined
      ? (Schema.make<Schema.Top>(data.type) as RuntimeSchema)
      : success
  const compiled = {
    decode: inputs.map((schema) => Schema.decodeUnknownEffect(schema)),
    encode: Schema.encodeUnknownEffect(output),
    noContent,
  } satisfies CompiledEndpoint
  compiledEndpoints.set(endpoint, compiled)
  return compiled
}

/**
 * Adapts a Promise plugin into an Effect plugin so the existing Effect-only
 * Core plugin runtime can run it unchanged.
 *
 * Hook registrations created during the async `setup` attach to the plugin's
 * scope, so unloading the plugin disposes them. The captured fiber context
 * preserves boot-time batching, so Promise-plugin transforms still coalesce
 * into one reload per domain.
 */
export function fromPromise(plugin: Plugin) {
  return define({
    id: plugin.id,
    effect: (host) =>
      Effect.gen(function* () {
        const [{ ClientApi }, { OpenCodeEvent }, { SessionNotFoundError }] = yield* Effect.promise(() =>
          Promise.all([
            import("@opencode/protocol/client"),
            import("@opencode/protocol/groups/event"),
            import("@opencode/protocol/errors"),
          ]),
        )
        const encodeOpenCodeEvent = sharedEventEncoder(OpenCodeEvent)
        const AgentEndpoints = ClientApi.groups["server.agent"].endpoints
        const CommandEndpoints = ClientApi.groups["server.command"].endpoints
        const CredentialEndpoints = ClientApi.groups["server.credential"].endpoints
        const ExperimentalEndpoints = ClientApi.groups["server.experimental"].endpoints
        const GenerateEndpoints = ClientApi.groups["server.generate"].endpoints
        const IntegrationEndpoints = ClientApi.groups["server.integration"].endpoints
        const McpEndpoints = ClientApi.groups["server.mcp"].endpoints
        const ModelEndpoints = ClientApi.groups["server.model"].endpoints
        const PluginEndpoints = ClientApi.groups["server.plugin"].endpoints
        const PermissionEndpoints = ClientApi.groups["server.permission"].endpoints
        const ProviderEndpoints = ClientApi.groups["server.provider"].endpoints
        const ReferenceEndpoints = ClientApi.groups["server.reference"].endpoints
        const SessionEndpoints = ClientApi.groups["server.session"].endpoints
        const SkillEndpoints = ClientApi.groups["server.skill"].endpoints
        const VcsEndpoints = ClientApi.groups["server.vcs"].endpoints
        const WebSearchEndpoints = ClientApi.groups["server.websearch"].endpoints
        const WorktreeEndpoints = ClientApi.groups["server.worktree"].endpoints
        const runtime = yield* Effect.context<Scope.Scope>()
        // While the plugin's cleanup runs, the context of the unload (e.g. the host's reload batch). Disposals the
        // plugin makes from its cleanup must join that unload instead of the setup-time context, whose batch is over.
        let releasing: Context.Context<never> | undefined
        const streams = yield* makeStreams()

        // Run a hook registration on the plugin scope and resolve once it is registered.
        const register = (effect: Effect.Effect<HostRegistration, never, Scope.Scope>): Promise<Registration> =>
          Effect.runPromiseWith(runtime)(effect).then((registration) => ({
            dispose: () => Effect.runPromiseWith(releasing ?? runtime)(registration.dispose),
          }))

        const run = <A, E>(effect: Effect.Effect<A, E>) => Effect.runPromiseWith(runtime)(effect)

        const promiseExecutor =
          (execute: Tool.Info["execute"]): Info["execute"] =>
          (input, context) =>
            Effect.runPromiseWith(runtime)(
              execute(input, {
                ...context,
                progress: (update) => Effect.promise(() => context.progress(update)),
              }),
              { signal: context.signal },
            )

        // Only execute.before may reject a call; a rejection fails that call alone, like an Effect hook.
        const adaptToolHook: {
          readonly [Name in keyof ToolHooks]: (
            callback: (event: ToolHooks[Name]) => Promise<void> | void,
          ) => Parameters<typeof host.tool.hook<Name>>[1]
        } = {
          "execute.before": (callback) => (event) => {
            const adapted: ToolHooks["execute.before"] = {
              ...event,
              info: event.info && { ...event.info, execute: promiseExecutor(event.info.execute) },
            }
            return Effect.tryPromise({
              try: () =>
                Promise.resolve(callback(adapted)).then(() => {
                  event.tool = adapted.tool
                  event.input = adapted.input
                }),
              catch: toolError,
            })
          },
          "execute.after": (callback) => (event) => {
            const adapted: ToolHooks["execute.after"] = {
              ...event,
              info: event.info && { ...event.info, execute: promiseExecutor(event.info.execute) },
            }
            return Effect.promise(() =>
              Promise.resolve(callback(adapted)).then(() => {
                if (event.status === "completed" && adapted.status === "completed") event.result = adapted.result
                if (event.status === "error" && adapted.status === "error") event.error = adapted.error
              }),
            )
          },
        }

        const adaptApiMethod = <PromiseMethod>(
          endpoint: HttpApiEndpoint.Top,
          method: (input: never) => Effect.Effect<unknown, unknown>,
        ) => {
          const compiled = compileEndpoint(endpoint)
          return ((input?: unknown, options?: { readonly signal?: AbortSignal }) => {
            // The runner evaluates synchronously before it checks the signal, so an aborted call could start a mutation.
            if (options?.signal?.aborted) return Promise.reject(options.signal.reason)
            return Effect.runPromiseWith(runtime)(
              Effect.gen(function* () {
                // Match the generated Promise client, whose request body crosses JSON before endpoint decoding.
                const normalized = yield* Schema.encodeUnknownEffect(JsonInput)(input ?? {}).pipe(
                  Effect.flatMap(Schema.decodeUnknownEffect(JsonInput)),
                )
                const decoded = yield* Effect.forEach(compiled.decode, (decode) => decode(normalized))
                const result = yield* method(Object.assign({}, ...decoded) as never).pipe(
                  Effect.mapError((error) =>
                    isMissingSession(error)
                      ? new SessionNotFoundError({
                          sessionID: error.sessionID,
                          message: `Session not found: ${error.sessionID}`,
                        })
                      : error,
                  ),
                )
                if (compiled.noContent) return undefined
                return yield* compiled.encode(result)
              }),
              { signal: options?.signal },
            )
          }) as PromiseMethod
        }

        const transform =
          <Editor>(domain: {
            transform: (callback: (editor: Editor) => void) => Effect.Effect<HostRegistration, never, Scope.Scope>
          }) =>
          (callback: (editor: Editor) => void) =>
            register(
              domain.transform((editor) => {
                callback(editor)
              }),
            )

        const context2: PromiseContext = {
          app: host.app,
          location: host.location,
          options: host.options,
          agent: {
            get: adaptApiMethod(AgentEndpoints["agent.get"], host.agent.get),
            list: adaptApiMethod(AgentEndpoints["agent.list"], host.agent.list),
            transform: transform(host.agent),
            reload: () => run(host.agent.reload()),
          },
          aisdk: {
            hook: (name, callback, options) =>
              register(
                host.aisdk.hook(name, (event) => Effect.promise(() => Promise.resolve(callback(event))), options),
              ),
          },
          command: {
            list: adaptApiMethod(CommandEndpoints["command.list"], host.command.list),
            transform: (callback) =>
              register(
                host.command.transform((editor) =>
                  callback({
                    add: (definition) =>
                      editor.add({
                        ...definition,
                        execute: (input) =>
                          Effect.tryPromise({ try: () => definition.execute(input), catch: (cause) => cause }),
                      }),
                  }),
                ),
              ),
            reload: () => run(host.command.reload()),
          },
          credential: {
            activate: adaptApiMethod(CredentialEndpoints["credential.activate"], host.credential.activate),
          },
          event: {
            subscribe: <
              Type extends Exclude<OpenCodeEvent["type"], "server.connected" | `experimental.space.${string}`>,
            >(
              options?: SubscribeOptions<Type>,
            ) =>
              streams(
                host.event.subscribe({ types: options?.types }).pipe(
                  Stream.mapEffect((event) => encodeOpenCodeEvent(event)),
                  Stream.map((event) => event as SelectedEvent<OpenCodeEvent, Type>),
                ),
                options,
              ),
          },
          experimental: {
            terminal: {
              read: adaptApiMethod(ExperimentalEndpoints["persistentPty.read"], host.experimental.terminal.read),
            },
            generate: {
              text: adaptApiMethod(GenerateEndpoints["generate.text"], host.experimental.generate.text),
              image: adaptApiMethod(GenerateEndpoints["generate.image"], host.experimental.generate.image),
              decisions: adaptApiMethod(GenerateEndpoints["generate.decisions"], host.experimental.generate.decisions),
              transcription: adaptApiMethod(
                GenerateEndpoints["generate.transcription"],
                host.experimental.generate.transcription,
              ),
            },
            artifact: {
              reload: () => run(host.experimental.artifact.reload()),
              transform: (callback) =>
                register(
                  host.experimental.artifact.transform((editor) => {
                    callback({
                      add: (definition) => {
                        const read = definition.read
                        editor.add({
                          ...definition,
                          destination: (target) => attempt((signal) => definition.destination(target, { signal })),
                          create: (input) => attempt((signal) => definition.create(input, { signal })),
                          read: read && ((id, receipt) => attempt((signal) => read(id, receipt, { signal }))),
                          update: (id, input) => attempt((signal) => definition.update(id, input, { signal })),
                          delete: (id, receipt) => attempt((signal) => definition.delete(id, receipt, { signal })),
                        })
                      },
                      remove: editor.remove,
                      default: editor.default,
                    })
                  }),
                ),
            },
            automation: {
              create: adaptApiMethod(ExperimentalEndpoints["automation.create"], host.experimental.automation.create),
              list: adaptApiMethod(ExperimentalEndpoints["automation.list"], host.experimental.automation.list),
              delete: adaptApiMethod(ExperimentalEndpoints["automation.delete"], host.experimental.automation.delete),
            },
            push: {
              hook: (name, callback) =>
                register(
                  host.experimental.push.hook(name, (event) => Effect.promise(() => Promise.resolve(callback(event)))),
                ),
              send: (notification) =>
                run(
                  Schema.decodeUnknownEffect(Session.ID)(notification.sessionID).pipe(
                    Effect.flatMap((sessionID) => host.experimental.push.send({ ...notification, sessionID })),
                  ),
                ),
              clear: (ids) => run(host.experimental.push.clear(ids)),
            },
          },
          generate: {
            text: adaptApiMethod(GenerateEndpoints["generate.text"], host.generate.text),
          },
          model: {
            list: adaptApiMethod(ModelEndpoints["model.list"], host.model.list),
            default: adaptApiMethod(ModelEndpoints["model.default"], host.model.default),
            transform: transform(host.model),
            reload: () => run(host.model.reload()),
          },
          provider: {
            list: adaptApiMethod(ProviderEndpoints["provider.list"], host.provider.list),
            get: adaptApiMethod(ProviderEndpoints["provider.get"], host.provider.get),
            transform: transform(host.provider),
            reload: () => run(host.provider.reload()),
          },
          integration: {
            list: adaptApiMethod(IntegrationEndpoints["integration.list"], host.integration.list),
            get: adaptApiMethod(IntegrationEndpoints["integration.get"], host.integration.get),
            connect: {
              key: adaptApiMethod(IntegrationEndpoints["integration.connect.key"], host.integration.connect.key),
              external: adaptApiMethod(
                IntegrationEndpoints["integration.connect.external"],
                host.integration.connect.external,
              ),
            },
            oauth: {
              connect: adaptApiMethod(
                IntegrationEndpoints["integration.oauth.connect"],
                host.integration.oauth.connect,
              ),
              status: adaptApiMethod(IntegrationEndpoints["integration.oauth.status"], host.integration.oauth.status),
              complete: adaptApiMethod(
                IntegrationEndpoints["integration.oauth.complete"],
                host.integration.oauth.complete,
              ),
              cancel: adaptApiMethod(IntegrationEndpoints["integration.oauth.cancel"], host.integration.oauth.cancel),
            },
            command: {
              connect: adaptApiMethod(
                IntegrationEndpoints["integration.command.connect"],
                host.integration.command.connect,
              ),
              status: adaptApiMethod(
                IntegrationEndpoints["integration.command.status"],
                host.integration.command.status,
              ),
              cancel: adaptApiMethod(
                IntegrationEndpoints["integration.command.cancel"],
                host.integration.command.cancel,
              ),
            },
            transform: (callback) =>
              register(
                host.integration.transform((editor) =>
                  callback({
                    list: editor.list,
                    get: editor.get,
                    update: editor.update,
                    remove: editor.remove,
                    method: {
                      list: editor.method.list,
                      update: (input) => {
                        if (!("authorize" in input)) return editor.method.update(input)
                        const refresh = input.refresh
                        const revoke = input.revoke
                        editor.method.update({
                          ...input,
                          authorize: (answer) =>
                            Effect.tryPromise({ try: () => input.authorize(answer), catch: (error) => error }).pipe(
                              Effect.map((authorization) => {
                                if (authorization.mode === "code")
                                  return {
                                    ...authorization,
                                    // A rejected code keeps its own error, which the client shows as is.
                                    callback: (code: string) =>
                                      Effect.tryPromise({
                                        try: () => authorization.callback(code),
                                        catch: (error) => error,
                                      }),
                                  }
                                const submit = authorization.submit
                                return {
                                  ...authorization,
                                  callback: Effect.promise(() => authorization.callback),
                                  // A rejected paste keeps its own error, which the dialog shows as is.
                                  submit: submit
                                    ? (redirect: string) =>
                                        Effect.tryPromise({ try: () => submit(redirect), catch: (error) => error })
                                    : undefined,
                                }
                              }),
                            ),
                          refresh:
                            refresh === undefined
                              ? undefined
                              : (credential) =>
                                  Effect.tryPromise({ try: () => refresh(credential), catch: (error) => error }),
                          revoke:
                            revoke === undefined
                              ? undefined
                              : (credential) =>
                                  Effect.tryPromise({ try: () => revoke(credential), catch: (error) => error }),
                        })
                      },
                      remove: editor.method.remove,
                    },
                  }),
                ),
              ),
            reload: () => run(host.integration.reload()),
            connection: {
              active: (id) => Effect.runPromiseWith(runtime)(host.integration.connection.active(id)),
              resolve: (connection) => Effect.runPromiseWith(runtime)(host.integration.connection.resolve(connection)),
              status: (input) => run(host.integration.connection.status(input)),
            },
          },
          mcp: {
            list: adaptApiMethod(McpEndpoints["mcp.list"], host.mcp.list),
            transform: transform(host.mcp),
            reload: () => run(host.mcp.reload()),
          },
          permission: {
            hook: (name, callback) =>
              register(host.permission.hook(name, (event) => Effect.promise(() => Promise.resolve(callback(event))))),
            list: adaptApiMethod(PermissionEndpoints["session.permission.list"], host.permission.list),
            get: adaptApiMethod(PermissionEndpoints["session.permission.get"], host.permission.get),
            reply: adaptApiMethod(PermissionEndpoints["session.permission.reply"], host.permission.reply),
            assert: (input) =>
              run(Schema.decodeUnknownEffect(AssertInput)(input).pipe(Effect.flatMap(host.permission.assert))),
          },
          plugin: {
            list: adaptApiMethod(PluginEndpoints["plugin.list"], host.plugin.list),
          },
          reference: {
            list: adaptApiMethod(ReferenceEndpoints["reference.list"], host.reference.list),
            transform: transform(host.reference),
            reload: () => run(host.reference.reload()),
          },
          rpc: yield* rpcFromEffect(host.rpc, streams),
          skill: {
            list: adaptApiMethod(SkillEndpoints["skill.list"], host.skill.list),
            transform: transform(host.skill),
            reload: () => run(host.skill.reload()),
          },
          storage: {
            get: (key) => run(host.storage.get(key)),
            set: (key, value) => run(host.storage.set(key, value)),
            remove: (key) => run(host.storage.remove(key)),
            scan: (options) => run(host.storage.scan(options)),
          },
          tool: {
            reload: () => run(host.tool.reload()),
            list: () =>
              run(host.tool.list()).then((tools) =>
                tools.map((tool) => ({ ...tool, execute: promiseExecutor(tool.execute) })),
              ),
            transform: (callback) =>
              register(
                host.tool.transform((editor) =>
                  callback({
                    list: () => editor.list().map((tool) => ({ ...tool, execute: promiseExecutor(tool.execute) })),
                    get: (id) => {
                      const tool = editor.get(id)
                      return tool ? { ...tool, execute: promiseExecutor(tool.execute) } : undefined
                    },
                    namespace: editor.namespace,
                    add: (tool: Info) =>
                      editor.add({
                        ...tool,
                        execute: (input, context) => executePromiseTool(tool, input, context),
                      }),
                    update: (id, update) =>
                      editor.update(id, (tool) => {
                        const original = tool.execute
                        const wrapped = promiseExecutor(original)
                        const value: Info = {
                          ...tool,
                          execute: wrapped,
                        }
                        update(value)
                        Object.assign(tool, value, {
                          output: value.output,
                          freeform: value.freeform,
                          options: value.options,
                          execute:
                            value.execute === wrapped
                              ? original
                              : (input: Parameters<Info["execute"]>[0], context: Tool.Context) =>
                                  executePromiseTool(value, input, context),
                        })
                      }),
                    remove: editor.remove,
                  }),
                ),
              ),
            hook: (name, callback) => register(host.tool.hook(name, adaptToolHook[name](callback))),
          },
          vcs: {
            get: adaptApiMethod(VcsEndpoints["vcs.get"], host.vcs.get),
            base: adaptApiMethod(VcsEndpoints["vcs.base"], host.vcs.base),
            branch: {
              list: adaptApiMethod(VcsEndpoints["vcs.branch.list"], host.vcs.branch.list),
            },
            status: adaptApiMethod(VcsEndpoints["vcs.status"], host.vcs.status),
            diff: adaptApiMethod(VcsEndpoints["vcs.diff"], host.vcs.diff),
            reload: () => run(host.vcs.reload()),
            transform: (callback) =>
              register(
                host.vcs.transform((editor) => {
                  callback({
                    add: (definition) => {
                      const init = definition.init?.bind(definition)
                      const base = definition.base?.bind(definition)
                      editor.add({
                        id: definition.id,
                        name: definition.name,
                        init: init ? (input) => attempt((signal) => init(input, { signal })) : undefined,
                        info: (input) => attempt((signal) => definition.info(input, { signal })),
                        base: base ? (input) => attempt((signal) => base(input, { signal })) : undefined,
                        branches: (input) => attempt((signal) => definition.branches(input, { signal })),
                        status: (input) => attempt((signal) => definition.status(input, { signal })),
                        diff: (input) => attempt((signal) => definition.diff(input, { signal })),
                      })
                    },
                    default: editor.default,
                  })
                }),
              ),
          },
          websearch: {
            providers: adaptApiMethod(WebSearchEndpoints["websearch.providers"], host.websearch.providers),
            query: adaptApiMethod(WebSearchEndpoints["websearch.query"], host.websearch.query),
            reload: () => run(host.websearch.reload()),
            transform: (callback) =>
              register(
                host.websearch.transform((editor) => {
                  callback({
                    add: (definition) =>
                      editor.add({
                        id: definition.id,
                        name: definition.name,
                        execute: (input) => attempt((signal) => definition.execute(input, { signal })),
                      }),
                    default: editor.default,
                  })
                }),
              ),
          },
          worktree: {
            list: adaptApiMethod(WorktreeEndpoints["worktree.list"], host.worktree.list),
            create: adaptApiMethod(WorktreeEndpoints["worktree.create"], host.worktree.create),
            remove: adaptApiMethod(WorktreeEndpoints["worktree.remove"], host.worktree.remove),
            refresh: adaptApiMethod(WorktreeEndpoints["worktree.refresh"], host.worktree.refresh),
            reload: () => run(host.worktree.reload()),
            transform: (callback) =>
              register(
                host.worktree.transform((editor) =>
                  callback({
                    add: (definition) =>
                      editor.add({
                        id: definition.id,
                        create: (input) => attempt((signal) => definition.create(input, { signal })),
                        remove: (input) => attempt((signal) => definition.remove(input, { signal })),
                        list: (directory) => attempt((signal) => definition.list(directory, { signal })),
                      }),
                  }),
                ),
              ),
          },
          session: {
            hook: (name, callback, options) =>
              register(
                host.session.hook(name, (event) => Effect.promise(() => Promise.resolve(callback(event))), options),
              ),
            list: adaptApiMethod(SessionEndpoints["session.list"], host.session.list),
            create: adaptApiMethod(SessionEndpoints["session.create"], host.session.create),
            get: adaptApiMethod(SessionEndpoints["session.get"], host.session.get),
            remove: adaptApiMethod(SessionEndpoints["session.remove"], host.session.remove),
            switchAgent: adaptApiMethod(SessionEndpoints["session.switchAgent"], host.session.switchAgent),
            switchModel: adaptApiMethod(SessionEndpoints["session.switchModel"], host.session.switchModel),
            prompt: adaptApiMethod(SessionEndpoints["session.prompt"], host.session.prompt),
            generate: adaptApiMethod(SessionEndpoints["session.generate"], host.session.generate),
            command: adaptApiMethod(SessionEndpoints["session.command"], host.session.command),
            compact: adaptApiMethod(SessionEndpoints["session.compact"], host.session.compact),
            synthetic: adaptApiMethod(SessionEndpoints["session.synthetic"], host.session.synthetic),
            interrupt: adaptApiMethod(SessionEndpoints["session.interrupt"], host.session.interrupt),
            update: adaptApiMethod(SessionEndpoints["session.update"], host.session.update),
            move: adaptApiMethod(SessionEndpoints["session.move"], host.session.move),
            wait: adaptApiMethod(SessionEndpoints["session.wait"], host.session.wait),
            context: adaptApiMethod(SessionEndpoints["session.context"], host.session.context),
            form: {
              list: adaptApiMethod(SessionEndpoints["session.form.list"], host.session.form.list),
              create: adaptApiMethod(SessionEndpoints["session.form.create"], host.session.form.create),
              get: adaptApiMethod(SessionEndpoints["session.form.get"], host.session.form.get),
              reply: adaptApiMethod(SessionEndpoints["session.form.reply"], host.session.form.reply),
              cancel: adaptApiMethod(SessionEndpoints["session.form.cancel"], host.session.form.cancel),
            },
            instructions: {
              entry: {
                list: adaptApiMethod(
                  SessionEndpoints["session.instructions.entry.list"],
                  host.session.instructions.entry.list,
                ),
                put: adaptApiMethod(
                  SessionEndpoints["session.instructions.entry.put"],
                  host.session.instructions.entry.put,
                ),
                remove: adaptApiMethod(
                  SessionEndpoints["session.instructions.entry.remove"],
                  host.session.instructions.entry.remove,
                ),
              },
            },
          },
          shell: {
            hook: (name, callback) =>
              register(host.shell.hook(name, (event) => Effect.promise(() => Promise.resolve(callback(event))))),
          },
        }

        // Unlike `acquireRelease`, `Scope.addFinalizer` runs the cleanup in the unloading fiber's context, so
        // registrations the plugin disposes from it join the host's reload batch.
        const scope = yield* Scope.Scope
        yield* Effect.uninterruptible(
          Effect.gen(function* () {
            const cleanup = yield* Effect.promise(() => Promise.resolve(plugin.setup(context2)))
            // JavaScript plugins may return anything, such as a v1-style hooks object; only a function is a cleanup.
            if (typeof cleanup !== "function") return
            yield* Scope.addFinalizer(
              scope,
              Effect.gen(function* () {
                releasing = yield* Effect.context<never>()
                yield* Effect.promise(() => Promise.resolve(cleanup()))
              }).pipe(Effect.ensuring(Effect.sync(() => (releasing = undefined)))),
            )
          }),
        )
      }),
  })
}

function attempt<A>(evaluate: (signal: AbortSignal) => PromiseLike<A>) {
  return Effect.tryPromise({ try: evaluate, catch: (cause) => cause })
}

type RuntimeSchema = Schema.Codec<unknown, unknown>

interface CloneTask {
  readonly source: object
  readonly target: object
  readonly isArray: boolean
}

function isRecord(value: unknown): value is Record<PropertyKey, unknown> {
  return typeof value === "object" && value !== null
}

function isPlainObject(value: object) {
  const prototype: unknown = Object.getPrototypeOf(value)
  return prototype === Object.prototype || prototype === null
}

function isExoticObject(value: object) {
  return (
    types.isProxy(value) ||
    types.isDate(value) ||
    types.isRegExp(value) ||
    types.isMap(value) ||
    types.isSet(value) ||
    types.isWeakMap(value) ||
    types.isWeakSet(value) ||
    types.isAnyArrayBuffer(value) ||
    types.isArrayBufferView(value) ||
    types.isPromise(value) ||
    types.isNativeError(value) ||
    types.isBoxedPrimitive(value) ||
    types.isArgumentsObject(value)
  )
}

function allocateClone(
  value: unknown,
  seen: Map<object, unknown>,
  worklist: Array<CloneTask>,
): { readonly ok: true; readonly value: unknown } | { readonly ok: false } {
  if (typeof value === "function") return { ok: false }
  if (!isRecord(value)) return { ok: true, value }
  if (isExoticObject(value)) return { ok: false }
  if (seen.has(value)) return { ok: true, value: seen.get(value) }
  if (Array.isArray(value)) {
    if (Object.getPrototypeOf(value) !== Array.prototype) return { ok: false }
    const target = new Array<unknown>(value.length)
    seen.set(value, target)
    worklist.push({ source: value, target, isArray: true })
    return { ok: true, value: target }
  }
  if (isPlainObject(value)) {
    const target: Record<PropertyKey, unknown> = {}
    if (Object.getPrototypeOf(value) === null) Object.setPrototypeOf(target, null)
    seen.set(value, target)
    worklist.push({ source: value, target, isArray: false })
    return { ok: true, value: target }
  }
  return { ok: false }
}

function copyOwnProperties(
  task: CloneTask,
  keys: ReadonlyArray<PropertyKey>,
  seen: Map<object, unknown>,
  worklist: Array<CloneTask>,
) {
  for (const key of keys) {
    if (task.isArray && key === "length") continue
    const descriptor = Object.getOwnPropertyDescriptor(task.source, key)
    if (!descriptor || !("value" in descriptor)) return false
    const cloned = allocateClone(descriptor.value, seen, worklist)
    if (!cloned.ok) return false
    Object.defineProperty(task.target, key, {
      value: cloned.value,
      enumerable: descriptor.enumerable,
      writable: true,
      configurable: true,
    })
  }
  return true
}

function prepareSharedEvent(encoded: unknown): PreparedEvent {
  try {
    const seen = new Map<object, unknown>()
    const worklist: Array<CloneTask> = []
    const root = allocateClone(encoded, seen, worklist)
    if (!root.ok) return { kind: "uncacheable", first: encoded }
    while (worklist.length > 0) {
      const task = worklist.pop()
      if (!task) break
      if (!copyOwnProperties(task, Object.getOwnPropertyNames(task.source), seen, worklist)) {
        return { kind: "uncacheable", first: encoded }
      }
      if (!copyOwnProperties(task, Object.getOwnPropertySymbols(task.source), seen, worklist)) {
        return { kind: "uncacheable", first: encoded }
      }
    }
    for (const node of seen.values()) {
      if (isRecord(node)) Object.freeze(node)
    }
    return { kind: "frozen", value: root.value }
  } catch {
    return { kind: "uncacheable", first: encoded }
  }
}

function deliverPrepared(
  prepared: PreparedEvent,
  event: unknown,
  encode: EventEncoder,
  isOwner: boolean,
): Effect.Effect<unknown, Schema.SchemaError> {
  if (prepared.kind === "frozen") return Effect.succeed(prepared.value)
  if (isOwner && "first" in prepared) return Effect.succeed(prepared.first)
  return encode(event)
}

function sharedEventEncoder(schema: RuntimeSchema): EventEncoder {
  const existing = sharedEventEncoders.get(schema)
  if (existing) return existing
  const encode = Schema.encodeUnknownEffect(schema)
  const cache = new WeakMap<object, SharedEventEntry>()
  const shared: EventEncoder = (event) => {
    if (!isRecord(event)) return encode(event)
    return Effect.uninterruptibleMask((restore) =>
      Effect.suspend(() => {
        const cached = cache.get(event)
        if (cached !== undefined) {
          if (Exit.isExit(cached)) {
            return Exit.isFailure(cached) ? cached : deliverPrepared(cached.value, event, encode, false)
          }
          return restore(Deferred.await(cached)).pipe(
            Effect.flatMap((prepared) => deliverPrepared(prepared, event, encode, false)),
          )
        }
        const deferred = Deferred.makeUnsafe<PreparedEvent, Schema.SchemaError>()
        cache.set(event, deferred)
        return Effect.exit(Effect.suspend(() => encode(event)).pipe(Effect.map(prepareSharedEvent))).pipe(
          Effect.flatMap((exit) => {
            // Do not retain the uncacheable first result in the WeakMap or hand it to waiting subscribers.
            const settledForWaiters: Exit.Exit<PreparedEvent, Schema.SchemaError> =
              Exit.isSuccess(exit) && exit.value.kind === "uncacheable"
                ? Exit.succeed({ kind: "uncacheable" })
                : exit
            cache.set(event, settledForWaiters)
            Deferred.doneUnsafe(deferred, settledForWaiters)
            if (Exit.isFailure(exit)) return exit
            return deliverPrepared(exit.value, event, encode, true)
          }),
        )
      }),
    )
  }
  sharedEventEncoders.set(schema, shared)
  return shared
}

const toolError = (error: unknown) =>
  error instanceof Tool.Error
    ? error
    : new Tool.Error({ message: error instanceof Error ? error.message : String(error), error })

const executePromiseTool = (tool: Info, input: any, context: Tool.Context) =>
  Effect.tryPromise({
    try: (interrupted) => {
      // `signal` aborts when the call is interrupted, and also when the user stops the call once the tool has read
      // it. Reading it awaits `cancel`, which tells the step this tool stops on its own instead of being interrupted.
      const stopped = new AbortController()
      const finished = new AbortController()
      const signal = AbortSignal.any([interrupted, stopped.signal])
      // `cancel` stays out of the promise context; promise tools stop through `signal`.
      const { cancel, ...rest } = context
      let listening = false
      const listen = () => {
        if (listening || !cancel) return
        listening = true
        Effect.runPromise(cancel, { signal: AbortSignal.any([interrupted, finished.signal]) }).then(
          () => stopped.abort(),
          () => {},
        )
      }
      return Promise.resolve(
        tool.execute(input, {
          ...rest,
          get signal() {
            listen()
            return signal
          },
          progress: (update) => Effect.runPromise(context.progress(update), { signal: interrupted }),
        }),
      ).finally(() => finished.abort())
    },
    catch: toolError,
  })

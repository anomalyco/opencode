export * as McpTool from "./mcp.js"

import { ToolFailure } from "@opencode/ai/effect"
import { McpEvent } from "@opencode/schema/mcp-event"
import { Context, Effect, Fiber, type JsonSchema, Layer, Option, PubSub, Schema, Semaphore, Stream } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import type { Session } from "@opencode/schema/session"
import { extension } from "mime-types"
import { Bus } from "../bus.js"
import { Database } from "../database/database.js"
import { Flag } from "../flag.js"

import { Mcp } from "../mcp/index.js"
import { Mime } from "../mime.js"
import { Permission } from "../permission.js"
import { SessionCwdStore } from "../session/cwd-store.js"
import { SessionErrors } from "../session/error.js"
import { Tool } from "../tool.js"
import { ToolOutput } from "../tool-output.js"
import { ReadToolFileSystem } from "./read-filesystem.js"
import { effectiveName, normalizedName } from "./runtime.js"

const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))
const decodeAppResult = Schema.decodeUnknownEffect(Mcp.AppCallResult)

/**
 * Registry namespace and permission action names for MCP tools.
 */
export const namespace = (server: string) => normalizedName({ name: server })
export const name = (server: string, tool: string) =>
  effectiveName({ name: tool, options: { namespace: namespace(server) } })

/** Why an MCP App's view could not read a resource or call a tool, which goes back to the view. */
export class AppRefusedError extends Schema.TaggedError<AppRefusedError>()("McpTool.AppRefusedError", {
  message: Schema.String,
}) {}

export interface Interface {
  /**
   * Wait for the initial MCP tool registration, give servers still connecting a bounded chance to
   * finish, then bring the registry up to date without waiting for the debounced reload.
   */
  readonly flush: Effect.Effect<void>
  /**
   * Experimental: `flush` for a step of a Session, and the MCP tools to hide from its model. A Session whose client
   * draws MCP App views (see the `mcp_apps` flag) also waits for the servers' MCP Apps connections, and sees the tools
   * they list in place of the ones only other Sessions see.
   */
  readonly session: (sessionID: Session.ID) => Effect.Effect<ReadonlySet<string>>
  /**
   * Experimental: reads a resource for an MCP App's view in a Session. A view reads its server's `ui://` resources
   * freely; any other resource asks as `opencode_read_mcp_resource` does.
   */
  readonly appResource: (input: {
    readonly sessionID: Session.ID
    readonly server: string
    readonly uri: string
  }) => Effect.Effect<Mcp.ResourceContent, AppRefusedError | SessionErrors.NotFoundError | Mcp.NotFoundError>
  /**
   * Experimental: calls a tool for an MCP App's view in a Session, asking as the model's call of it would. Only tools
   * the server lets its app call run; a failed call is a result with `isError`, as the view expects.
   */
  readonly appCall: (input: {
    readonly sessionID: Session.ID
    readonly server: string
    readonly name: string
    readonly args: Record<string, unknown>
  }) => Effect.Effect<Mcp.AppCallResult, AppRefusedError | SessionErrors.NotFoundError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/McpTool") {}

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const mcp = yield* Mcp.Service
    const tools = yield* Tool.Service
    const bus = yield* Bus.Service
    const permission = yield* Permission.Service
    const toolOutput = yield* ToolOutput.Service
    const db = (yield* Database.Service).db
    const apps = yield* Flag.enabled("mcp_apps")
    const lock = Semaphore.makeUnsafe(1)
    let discovered: Mcp.Tool[] = []
    // MCP Apps: what the servers list for Sessions whose client draws views, and the registry names each kind of
    // Session goes without, since a server may list other tools to a client that declares the extension.
    let viewed: Mcp.Tool[] = []
    let hidden = { views: new Set<string>(), plain: new Set<string>() }
    const discover = Effect.gen(function* () {
      discovered = yield* mcp.tools()
      viewed = apps ? yield* mcp.tools({ apps: true }) : discovered
    })
    const drawsViews = (sessionID: Session.ID) =>
      apps ? SessionCwdStore.readMcpApps(db, sessionID) : Effect.succeed(false)

    // Register once after initial discovery; only subsequent updates need a debounced reload.
    const initial = yield* lock
      .withPermit(
        Effect.gen(function* () {
          yield* discover
          yield* tools.transform((editor) => {
            const key = (tool: Mcp.Tool) => name(tool.server, tool.name)
            // A tool the server shows only to its app is never offered to the model.
            const offered = (list: Mcp.Tool[]) =>
              new Map(
                list.flatMap((tool) =>
                  apps && !Mcp.appView(tool).visibility.includes("model") ? [] : [[key(tool), tool] as const],
                ),
              )
            const plain = offered(discovered)
            const shown = offered(viewed)
            hidden = {
              views: new Set([...plain.keys()].filter((id) => !shown.has(id))),
              plain: new Set([...shown.keys()].filter((id) => !plain.has(id))),
            }
            // A tool both lists have is registered as the first connection lists it; a call runs the one its Session sees.
            for (const tool of new Map([...shown, ...plain]).values()) {
              const variants = { plain: plain.get(key(tool)), views: shown.get(key(tool)) }
              editor.add({
                name: tool.name,
                options: {
                  namespace: namespace(tool.server),
                  // MCP only defines idempotentHint for tools that write; a read-only tool is safe to repeat too.
                  codemode:
                    tool.codemode === false
                      ? false
                      : tool.annotations?.readOnlyHint === true || tool.annotations?.idempotentHint === true
                        ? { idempotent: true }
                        : true,
                },
                description: tool.description ?? "",
                input: tool.inputSchema as JsonSchema.JsonSchema,
                output: (tool.outputSchema ?? {}) as JsonSchema.JsonSchema,
                execute: (input, context) =>
                  Effect.gen(function* () {
                    yield* permission.assert({
                      action: name(tool.server, tool.name),
                      resources: ["*"],
                      save: ["*"],
                      metadata: { input: input ?? {} },
                      ...Permission.invocation(context),
                    })
                    const draws = yield* drawsViews(context.sessionID)
                    const variant = (draws ? variants.views : variants.plain) ?? tool
                    const view = apps ? Mcp.appView(variant).resourceUri : undefined
                    const result = yield* mcp
                      .callTool({
                        server: tool.server,
                        name: tool.name,
                        args: (input ?? {}) as Record<string, unknown>,
                        sessionID: context.sessionID,
                        apps: draws,
                      })
                      .pipe(
                        Effect.catchTags({
                          "MCP.NotFoundError": (error) =>
                            new ToolFailure({ message: `MCP server "${error.server}" is not available` }),
                          "MCP.ToolCallError": (error) => new ToolFailure({ message: error.message }),
                        }),
                      )
                    if (result.isError)
                      return yield* new ToolFailure({
                        message:
                          result.content
                            .flatMap((part) => (part.type === "text" ? [part.text] : []))
                            .join("\n")
                            .trim() || "MCP tool returned an error",
                      })
                    const content = yield* Effect.forEach(result.content, (part) => toContent(part, toolOutput))
                    const text = content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n")
                    const output = () => {
                      if (result.structured !== undefined) return result.structured
                      if (text === "") return null
                      // Agents assume JSON returned as text is already an object, so parse it when the server declares no schema.
                      if (variant.outputSchema === undefined && (text.startsWith("{") || text.startsWith("[")))
                        return Option.getOrElse(decodeJson(text), () => text)
                      return text
                    }
                    return {
                      output: output(),
                      ...(content.length === 0 ? {} : { content }),
                      // The app reads its view and calls the server back by these; the model never sees metadata.
                      ...(view
                        ? {
                            metadata: {
                              mcpApp: {
                                server: tool.server,
                                tool: tool.name,
                                resourceUri: view,
                                ...(result.structured === undefined ? {} : { structuredContent: result.structured }),
                                ...(result.meta ? { meta: result.meta } : {}),
                              },
                            },
                          }
                        : {}),
                    }
                  }).pipe(
                    Effect.mapError((error) => {
                      if (error instanceof ToolFailure) return error
                      if (error instanceof Permission.BlockedError)
                        return new ToolFailure({ message: error.message, error })
                      if (error instanceof Permission.CorrectedError)
                        return new ToolFailure({ message: error.feedback, error })
                      return new ToolFailure({ message: `Unable to execute ${name(tool.server, tool.name)}`, error })
                    }),
                  ),
              })
            }
          })
        }),
      )
      .pipe(Effect.forkScoped)
    const reconcile = lock.withPermit(
      Effect.gen(function* () {
        yield* discover
        yield* tools.reload()
      }),
    )
    // Each catalog refresh creates new tool objects, so identity shows whether the registry is behind.
    const same = (a: Mcp.Tool[], b: Mcp.Tool[]) => a.length === b.length && a.every((tool, index) => tool === b[index])
    const catchUp = Effect.gen(function* () {
      const current = yield* mcp.tools()
      if (!same(current, discovered) || (apps && !same(yield* mcp.tools({ apps: true }), viewed))) yield* reconcile
    })
    const flush = Effect.gen(function* () {
      yield* Fiber.await(initial)
      yield* mcp.awaitStartup()
      yield* catchUp
    })

    // Servers announce tools in bursts and each read loads the whole catalog, so settle and refresh
    // once. The bus subscription stays eager; only the already-open sliding subscription is debounced.
    const changes = yield* PubSub.sliding<void>(1)
    yield* bus.subscribe(McpEvent.ToolsChanged).pipe(
      Stream.runForEach(() => PubSub.publish(changes, undefined)),
      Effect.forkScoped({ startImmediately: true }),
    )
    const updates = yield* PubSub.subscribe(changes)
    yield* Stream.fromSubscription(updates).pipe(
      Stream.debounce("100 millis"),
      Stream.runForEach(() => reconcile),
      Effect.forkScoped({ startImmediately: true }),
    )
    const refuse = (message: string) => new AppRefusedError({ message })
    // A view acts for the user, so a denial or decline goes back to it rather than ending a step as a tool call's does.
    const ask = (input: Permission.AssertInput) =>
      permission.assert(input).pipe(
        Effect.catchDefect((defect) =>
          defect instanceof Permission.DeclinedError
            ? Effect.fail(refuse("The user declined the request"))
            : Effect.die(defect),
        ),
        Effect.catchTags({
          "Permission.BlockedError": (error) => Effect.fail(refuse(error.message)),
          "Permission.CorrectedError": (error) => Effect.fail(refuse(error.feedback)),
        }),
      )
    const enabled = apps ? Effect.void : Effect.fail(refuse("MCP Apps are not enabled"))

    return Service.of({
      appResource: Effect.fn("McpTool.appResource")(function* (input) {
        yield* enabled
        if (!input.uri.startsWith("ui://"))
          yield* ask({
            action: "opencode_read_mcp_resource",
            resources: [`${input.server}:${input.uri}`],
            save: [`${input.server}:*`],
            metadata: { server: input.server, uri: input.uri },
            sessionID: input.sessionID,
          })
        const content = yield* mcp
          .readResource({ server: input.server, uri: input.uri, apps: yield* drawsViews(input.sessionID) })
          .pipe(Effect.mapError((error) => (error instanceof Mcp.NotFoundError ? error : refuse(error.message))))
        if (!content) return yield* refuse(`MCP server "${input.server}" offers no resources`)
        return content
      }),
      appCall: Effect.fn("McpTool.appCall")(function* (input) {
        yield* enabled
        const draws = yield* drawsViews(input.sessionID)
        const tool = (yield* mcp.tools({ apps: draws })).find(
          (tool) => tool.server === input.server && tool.name === input.name,
        )
        // An app reaches only its own server's tools that the server lets it call; the route takes the server the view came from.
        if (!tool || !Mcp.appView(tool).visibility.includes("app"))
          return yield* refuse(`MCP server "${input.server}" has no tool "${input.name}" its app can call`)
        yield* ask({
          action: name(tool.server, tool.name),
          resources: ["*"],
          save: ["*"],
          metadata: { input: input.args, app: true },
          sessionID: input.sessionID,
        })
        return yield* mcp
          .callTool({ server: tool.server, name: tool.name, args: input.args, sessionID: input.sessionID, apps: draws })
          .pipe(
            Effect.flatMap((result) =>
              // Absent fields stay absent: the schema's optional keys refuse an explicit undefined.
              decodeAppResult({
                isError: result.isError,
                content: result.content.map(toBlock),
                ...(result.structured === undefined ? {} : { structuredContent: result.structured }),
                ...(result.meta === undefined ? {} : { _meta: result.meta }),
              }),
            ),
            Effect.catch((error) =>
              Effect.succeed({ isError: true, content: [{ type: "text", text: error.message }] }),
            ),
          )
      }),
      flush,
      session: Effect.fn("McpTool.session")(function* (sessionID) {
        yield* flush
        if (!(yield* drawsViews(sessionID))) return hidden.plain
        yield* mcp.awaitApps()
        yield* catchUp
        return hidden.views
      }),
    })
  }),
)

/** A result part back in the shape MCP sends it, for a view that reads the server's own blocks. */
const toBlock = (part: Mcp.ToolResultContent) => {
  if (part.type === "text") return { type: "text", text: part.text }
  if (part.uri !== undefined)
    return { type: "resource", resource: { uri: part.uri, mimeType: part.mimeType, blob: part.data } }
  const type = part.mimeType.startsWith("audio/") ? "audio" : "image"
  return { type, data: part.data, mimeType: part.mimeType }
}

// Only media the read tool also accepts is sent inline; other types would fail request lowering on every later turn.
const toContent = Effect.fnUntraced(function* (part: Mcp.ToolResultContent, toolOutput: ToolOutput.Interface) {
  if (part.type === "text") return { type: "text" as const, text: part.text }
  const mime = Mime.essence(part.mimeType)
  if (ReadToolFileSystem.MEDIA_MIMES.has(mime))
    // Send the bare type: request lowering and capability checks match it exactly, so parameters would fail every turn.
    return { type: "file" as const, uri: `data:${mime};base64,${part.data}`, mime }
  const bytes = Buffer.from(part.data, "base64")
  const label = part.uri ?? "content"
  if (Mime.isTextual(mime))
    return { type: "text" as const, text: `[Resource ${label} (${part.mimeType})]\n${bytes.toString("utf8")}` }
  const ext = extension(mime)
  const file = yield* toolOutput.save(bytes, ext ? `.${ext}` : "")
  return {
    type: "text" as const,
    text: `[Binary resource ${label} (${part.mimeType}, ${bytes.byteLength} bytes) saved to ${file}]`,
  }
})

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Tool.node, Mcp.node, Bus.node, Permission.node, ToolOutput.node, Flag.node, Database.node],
})

export * as McpTool from "./mcp.js"

import { ToolFailure } from "@opencode/ai/effect"
import { McpEvent } from "@opencode/schema/mcp-event"
import { Context, Effect, Fiber, type JsonSchema, Layer, Option, PubSub, Schema, Semaphore, Stream } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { isRecord } from "@opencode/util/record"
import type { Session } from "@opencode/schema/session"
import { extension } from "mime-types"
import { isDeepStrictEqual } from "node:util"
import { Bus } from "../bus.js"
import { Flag } from "../flag.js"

import { Mcp } from "../mcp/index.js"
import { Mime } from "../mime.js"
import { Permission } from "../permission.js"
import { SessionErrors } from "../session/error.js"
import { Tool } from "../tool.js"
import { ToolOutput } from "../tool-output.js"
import { ReadToolFileSystem } from "./read-filesystem.js"
import { effectiveName, normalizedName, stringify } from "./runtime.js"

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
    const apps = yield* Flag.enabled("mcp_apps")
    const lock = Semaphore.makeUnsafe(1)
    let discovered: Mcp.Tool[] = []

    // Register once after initial discovery; only subsequent updates need a debounced reload.
    const initial = yield* lock
      .withPermit(
        Effect.gen(function* () {
          discovered = yield* mcp.tools()
          yield* tools.transform((editor) => {
            for (const tool of discovered) {
              // MCP Apps: a tool the server shows only to its app is never offered to the model.
              if (apps && !appView(tool).visibility.includes("model")) continue
              const view = apps ? appView(tool).resourceUri : undefined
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
                    const result = yield* mcp
                      .callTool({
                        server: tool.server,
                        name: tool.name,
                        args: (input ?? {}) as Record<string, unknown>,
                        sessionID: context.sessionID,
                      })
                      .pipe(
                        Effect.catchTags({
                          "MCP.NotFoundError": (error) =>
                            new ToolFailure({ message: `MCP server "${error.server}" is not available` }),
                          "MCP.ToolCallError": (error) => new ToolFailure({ message: error.message }),
                        }),
                      )
                    if (result.isError) {
                      const text = result.content
                        .flatMap((part) => (part.type === "text" ? [part.text] : []))
                        .join("\n")
                        .trim()
                      const message =
                        result.structured != null && (context.codemode || !text)
                          ? JSON.stringify(result.structured)
                          : text || "MCP tool returned an error"
                      return yield* new ToolFailure({ message })
                    }
                    const converted = yield* Effect.forEach(result.content, (part) => toContent(part, toolOutput))
                    // Build Code Mode's fallback `output` from unprefixed resource text so schemaless JSON text
                    // resources still parse as objects in Code Mode.
                    const text = converted
                      .flatMap((item) => (item.content.type === "text" ? [item.rawText ?? item.content.text] : []))
                      .join("\n")
                    const content = modelContent(converted, result.structured)
                    const output = () => {
                      if (result.structured !== undefined) return result.structured
                      if (text === "") return null
                      // Agents assume JSON returned as text is already an object, so parse it when the server declares no schema.
                      if (tool.outputSchema === undefined && (text.startsWith("{") || text.startsWith("[")))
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
                                resourceUri: view,
                                // Text, links and text resources only: binary data is already kept once for the model, and the
                                // view can fetch it through the server.
                                content: result.blocks.filter(
                                  (block) =>
                                    block.type === "text" ||
                                    block.type === "resource_link" ||
                                    (block.type === "resource" && isRecord(block.resource) && "text" in block.resource),
                                ),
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
        const previous = discovered
        discovered = yield* mcp.tools()
        // Calls resolve the live client by name, so skip rebuilding the Code Mode catalog and swapping warm REPLs on no-op reconnects.
        if (isDeepStrictEqual(previous, discovered)) return
        yield* tools.reload()
      }),
    )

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
        Effect.catchDefect((defect) => {
          if (defect instanceof Permission.CancelledError) return Effect.fail(refuse(defect.message))
          if (defect instanceof Permission.DeclinedError) return Effect.fail(refuse("The user declined the request"))
          return Effect.die(defect)
        }),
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
          .readResource({ server: input.server, uri: input.uri })
          .pipe(Effect.mapError((error) => (error instanceof Mcp.NotFoundError ? error : refuse(error.message))))
        if (!content) return yield* refuse(`MCP server "${input.server}" offers no resources`)
        return content
      }),
      appCall: Effect.fn("McpTool.appCall")(function* (input) {
        yield* enabled
        const tool = (yield* mcp.tools()).find((tool) => tool.server === input.server && tool.name === input.name)
        // An app reaches only its own server's tools that the server lets it call; the route takes the server the view came from.
        if (!tool || !appView(tool).visibility.includes("app"))
          return yield* refuse(`MCP server "${input.server}" has no tool "${input.name}" its app can call`)
        yield* ask({
          action: name(tool.server, tool.name),
          resources: ["*"],
          save: ["*"],
          metadata: { input: input.args, app: true },
          sessionID: input.sessionID,
        })
        return yield* mcp
          .callTool({ server: tool.server, name: tool.name, args: input.args, sessionID: input.sessionID })
          .pipe(
            Effect.flatMap((result) =>
              // Absent fields stay absent: the schema's optional keys refuse an explicit undefined.
              decodeAppResult({
                isError: result.isError,
                content: result.blocks,
                ...(result.structured === undefined ? {} : { structuredContent: result.structured }),
                ...(result.meta === undefined ? {} : { _meta: result.meta }),
              }),
            ),
            Effect.catch((error) =>
              Effect.succeed({ isError: true, content: [{ type: "text", text: error.message }] }),
            ),
          )
      }),
      flush: Effect.gen(function* () {
        yield* Fiber.await(initial)
        yield* mcp.awaitStartup()
        // Each catalog refresh creates new tool objects, so identity shows whether the registry is behind.
        const current = yield* mcp.tools()
        if (current.length !== discovered.length || current.some((tool, index) => tool !== discovered[index]))
          yield* reconcile
      }),
    })
  }),
)

/** The view an MCP Apps tool names in `_meta.ui` and who may call it, which is everyone for other tools. */
const appView = (tool: Mcp.Tool) => {
  const ui = isRecord(tool._meta?.ui) ? tool._meta.ui : {}
  // `_meta["ui/resourceUri"]` is the extension's deprecated spelling, which servers still send.
  const uri = typeof ui.resourceUri === "string" ? ui.resourceUri : tool._meta?.["ui/resourceUri"]
  return {
    resourceUri: typeof uri === "string" && uri.startsWith("ui://") ? uri : undefined,
    visibility: Array.isArray(ui.visibility) ? ui.visibility : ["model", "app"],
  }
}

function formatResourceText(text: string, uri: string | undefined, mimeType?: string): string {
  if (uri === undefined) return text
  const header = mimeType ? `[Resource ${uri} (${mimeType})]` : `[Resource ${uri}]`
  return `${header}\n${text}`
}

type ConvertedContent = { readonly content: Tool.Content; readonly rawText?: string }

function matchesStructured(text: string, structured: unknown, serialized: string): boolean {
  if (text === serialized) return true
  const trimmed = text.trim()
  if (typeof structured === "string") return trimmed === JSON.stringify(structured)
  if (trimmed === serialized) return true
  if (!trimmed.startsWith("{") && !trimmed.startsWith("[")) return false
  return Option.match(decodeJson(trimmed), {
    onNone: () => false,
    onSome: (parsed) => isDeepStrictEqual(parsed, structured),
  })
}

function modelContent(converted: ReadonlyArray<ConvertedContent>, structured: unknown): Tool.Content[] {
  const content = converted.map((item) => item.content)
  if (content.length === 0 || structured === undefined || structured === null) return content
  const serialized = stringify(structured)
  if (converted.some((item) => item.rawText !== undefined && matchesStructured(item.rawText, structured, serialized)))
    return content
  return [...content, { type: "text", text: serialized }]
}

// Only media the read tool also accepts is sent inline; other types would fail request lowering on every later turn.
const toContent = Effect.fnUntraced(function* (
  part: Mcp.ToolResultContent,
  toolOutput: ToolOutput.Interface,
): Effect.fn.Return<ConvertedContent> {
  if (part.type === "text")
    return {
      content: { type: "text" as const, text: formatResourceText(part.text, part.uri, part.mimeType) },
      rawText: part.text,
    }
  const mime = Mime.essence(part.mimeType)
  if (ReadToolFileSystem.MEDIA_MIMES.has(mime))
    // Send the bare type: request lowering and capability checks match it exactly, so parameters would fail every turn.
    return { content: { type: "file" as const, uri: `data:${mime};base64,${part.data}`, mime } }
  const bytes = Buffer.from(part.data, "base64")
  const label = part.uri ?? "content"
  if (Mime.isTextual(mime)) {
    const rawText = bytes.toString("utf8")
    return { content: { type: "text" as const, text: formatResourceText(rawText, label, part.mimeType) }, rawText }
  }
  const ext = extension(mime)
  const file = yield* toolOutput.save(bytes, ext ? `.${ext}` : "")
  return {
    content: {
      type: "text" as const,
      text: `[Binary resource ${label} (${part.mimeType}, ${bytes.byteLength} bytes) saved to ${file}]`,
    },
  }
})

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Tool.node, Mcp.node, Bus.node, Permission.node, ToolOutput.node, Flag.node],
})

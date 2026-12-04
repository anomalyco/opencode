export * as McpTool from "./mcp.js"

import { ToolFailure } from "@opencode/ai/effect"
import { McpEvent } from "@opencode/schema/mcp-event"
import { Context, Effect, Fiber, type JsonSchema, Layer, Option, PubSub, Schema, Semaphore, Stream } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { isDeepStrictEqual } from "node:util"
import { extension } from "mime-types"
import { Bus } from "../bus.js"

import { Mcp } from "../mcp/index.js"
import { Mime } from "../mime.js"
import { Permission } from "../permission.js"
import { Tool } from "../tool.js"
import { ToolOutput } from "../tool-output.js"
import { ReadToolFileSystem } from "./read-filesystem.js"
import { effectiveName, normalizedName, stringify } from "./runtime.js"

const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))

/**
 * Registry namespace and permission action names for MCP tools.
 */
export const namespace = (server: string) => normalizedName({ name: server })
export const name = (server: string, tool: string) =>
  effectiveName({ name: tool, options: { namespace: namespace(server) } })

export interface Interface {
  /**
   * Wait for the initial MCP tool registration, give servers still connecting a bounded chance to
   * finish, then bring the registry up to date without waiting for the debounced reload.
   */
  readonly flush: Effect.Effect<void>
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
    const lock = Semaphore.makeUnsafe(1)
    let discovered: Mcp.Tool[] = []

    // Register once after initial discovery; only subsequent updates need a debounced reload.
    const initial = yield* lock
      .withPermit(
        Effect.gen(function* () {
          discovered = yield* mcp.tools()
          yield* tools.transform((editor) => {
            for (const tool of discovered) {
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
                    if (result.isError) return yield* new ToolFailure({ message: errorMessage(result) })
                    const baseContent = yield* Effect.forEach(result.content, (part) => toContent(part, toolOutput))
                    // Build Code Mode's fallback `output` before model-only `[Resource ...]` headers on UTF-8 text
                    // resources, so schemaless JSON text resources still parse as objects in Code Mode.
                    const text = result.content
                      .flatMap((part, index) => {
                        if (part.type === "text") return [part.text]
                        const converted = baseContent[index]
                        return converted?.type === "text" ? [converted.text] : []
                      })
                      .join("\n")
                    const content = modelContent(baseContent, result.structured)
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
        discovered = yield* mcp.tools()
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
    return Service.of({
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

function formatResourceText(text: string, uri: string | undefined, mimeType?: string): string {
  if (uri === undefined) return text
  const header = mimeType ? `[Resource ${uri} (${mimeType})]` : `[Resource ${uri}]`
  return `${header}\n${text}`
}

function decodeTextualMedia(part: Extract<Mcp.ToolResultContent, { type: "media" }>): string | undefined {
  const mime = part.mimeType.split(";", 1)[0].trim().toLowerCase()
  if (!Mime.isTextual(mime)) return undefined
  return formatResourceText(Buffer.from(part.data, "base64").toString("utf8"), part.uri ?? "content", part.mimeType)
}

function matchesStructured(text: string, structured: unknown, serialized: string): boolean {
  const trimmed = text.trim()
  if (trimmed === serialized) return true
  if (!trimmed.startsWith("{") && !trimmed.startsWith("[")) return false
  return Option.match(decodeJson(trimmed), {
    onNone: () => false,
    onSome: (parsed) => isDeepStrictEqual(parsed, structured),
  })
}

function modelContent(content: Tool.Content[], structured: unknown): Tool.Content[] {
  if (content.length === 0 || structured === undefined || structured === null) return content
  const serialized = stringify(structured)
  if (content.some((part) => part.type === "text" && matchesStructured(part.text, structured, serialized)))
    return content
  return [...content, { type: "text", text: serialized }]
}

function errorMessage(result: Mcp.ToolResult): string {
  const parts = result.content.flatMap((part) => {
    if (part.type === "text") return [formatResourceText(part.text, part.uri, part.mimeType)]
    const decoded = decodeTextualMedia(part)
    return decoded === undefined ? [] : [decoded]
  })
  const text = parts.join("\n").trim()
  if (result.structured === undefined || result.structured === null) return text || "MCP tool returned an error"
  const serialized = stringify(result.structured)
  if (text === "" || matchesStructured(text, result.structured, serialized)) return serialized
  return `${text}\n${serialized}`
}

// Only media the read tool also accepts is sent inline; other types would fail request lowering on every later turn.
const toContent = Effect.fnUntraced(function* (part: Mcp.ToolResultContent, toolOutput: ToolOutput.Interface) {
  if (part.type === "text") return { type: "text" as const, text: formatResourceText(part.text, part.uri, part.mimeType) }
  const mime = part.mimeType.split(";", 1)[0].trim().toLowerCase()
  if (ReadToolFileSystem.MEDIA_MIMES.has(mime))
    return { type: "file" as const, uri: `data:${part.mimeType};base64,${part.data}`, mime: part.mimeType }
  const decoded = decodeTextualMedia(part)
  if (decoded !== undefined) return { type: "text" as const, text: decoded }
  const bytes = Buffer.from(part.data, "base64")
  const label = part.uri ?? "content"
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
  deps: [Tool.node, Mcp.node, Bus.node, Permission.node, ToolOutput.node],
})

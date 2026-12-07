import type { McpAppCallResult, McpResourceContent } from "@opencode/client/promise"
import { Effect, Option, Schema } from "effect"
import type { ToolProps } from "./tool-renderer"

/** The MCP Apps protocol version OpenCode speaks to views, from the extension's stable spec. */
export const MCP_APP_PROTOCOL = "2026-01-26"

/** The tallest a view grows inline before it scrolls inside its frame. */
export const MCP_APP_MAX_HEIGHT = 640

const JsonRecord = Schema.Record(Schema.String, Schema.Json)

// A field of the wrong type decodes as absent, so one bad field does not discard its neighbours.
function lenient<S extends Schema.Top>(schema: S) {
  return Schema.optionalKey(schema.pipe(Schema.catchDecoding(() => Effect.succeedNone)))
}

/** A call of a tool with an MCP App, as the server records it in the call's metadata (`mcpApp`). */
const Call = Schema.Struct({
  server: Schema.String,
  tool: Schema.String,
  resourceUri: Schema.String,
  structuredContent: lenient(Schema.Json),
  meta: lenient(JsonRecord),
})

export type McpAppCall = typeof Call.Type

const decodeCall = Schema.decodeUnknownOption(Schema.Struct({ mcpApp: Call }))

const Domains = lenient(Schema.Array(Schema.String))

const Granted = lenient(JsonRecord)

/** The view's own settings in its resource's `_meta.ui`. */
const decodeViewMeta = Schema.decodeUnknownOption(
  Schema.Struct({
    ui: lenient(
      Schema.Struct({
        csp: lenient(
          Schema.Struct({
            connectDomains: Domains,
            resourceDomains: Domains,
            frameDomains: Domains,
            baseUriDomains: Domains,
          }),
        ),
        permissions: lenient(
          Schema.Struct({ camera: Granted, microphone: Granted, geolocation: Granted, clipboardWrite: Granted }),
        ),
        prefersBorder: lenient(Schema.Boolean),
      }),
    ),
  }),
)

const RequestId = Schema.Union([Schema.String, Schema.Number])

type RequestId = typeof RequestId.Type

/** A JSON-RPC message from a view's frame: a request when it has an `id`, a notification otherwise. */
const Message = Schema.Struct({
  jsonrpc: Schema.Literal("2.0"),
  id: Schema.optionalKey(RequestId),
  method: Schema.String,
  params: Schema.optionalKey(Schema.Unknown),
})

export type McpAppMessage = typeof Message.Type

export const decodeMcpAppMessage = Schema.decodeUnknownOption(Message)

const decodeInitialize = Schema.decodeUnknownOption(Schema.Struct({ protocolVersion: lenient(Schema.String) }))

const decodeToolCall = Schema.decodeUnknownOption(
  Schema.Struct({ name: Schema.String, arguments: lenient(JsonRecord) }),
)

const decodeRead = Schema.decodeUnknownOption(Schema.Struct({ uri: Schema.String }))

const decodeLink = Schema.decodeUnknownOption(Schema.Struct({ url: Schema.String }))

const decodeSize = Schema.decodeUnknownOption(Schema.Struct({ height: Schema.Finite }))

const decodeErrorMessage = Schema.decodeUnknownOption(Schema.Struct({ message: Schema.String }))

/** The message of a failure a host call rejected with, when it has one. */
export const mcpAppErrorMessage = (error: Error | string) =>
  Option.getOrUndefined(decodeErrorMessage(error))?.message ?? String(error)

export type McpAppPermission = "camera" | "microphone" | "geolocation" | "clipboardWrite"

export type McpAppCsp = {
  readonly connectDomains: readonly string[]
  readonly resourceDomains: readonly string[]
  readonly frameDomains: readonly string[]
  readonly baseUriDomains: readonly string[]
}

/** A view ready to load: its HTML with OpenCode's CSP added, and what its frame grants. */
export type McpAppDocument = {
  readonly html: string
  /** The frame's `allow` attribute, from the permissions the view asks for. */
  readonly allow: string
  readonly border: boolean
  readonly csp: McpAppCsp
  readonly permissions: readonly McpAppPermission[]
}

export type McpAppHostContext = {
  readonly theme: "light" | "dark"
  readonly locale: string
  readonly timeZone: string
}

/** What the view's frame asks of the app around it. */
export type McpAppHost = {
  readonly call: (name: string, args: typeof JsonRecord.Type) => Promise<McpAppCallResult>
  readonly read: (uri: string) => Promise<McpResourceContent>
  readonly openLink: (url: string) => void
  readonly resize: (height: number) => void
  readonly context: () => McpAppHostContext
  readonly version: string
}

/** A message to a view's frame. */
export type McpAppOutgoing =
  | { readonly jsonrpc: "2.0"; readonly id: RequestId; readonly result: unknown }
  | {
      readonly jsonrpc: "2.0"
      readonly id: RequestId
      readonly error: { readonly code: number; readonly message: string }
    }
  | { readonly jsonrpc: "2.0"; readonly id?: RequestId; readonly method: string; readonly params: unknown }

export function mcpAppCall(metadata: ToolProps["metadata"]) {
  return Option.getOrUndefined(decodeCall(metadata))?.mcpApp
}

/** The view in a `resources/read` result, or undefined when the server sent no HTML for it. */
export function mcpAppDocument(content: McpResourceContent, uri: string): McpAppDocument | undefined {
  const part = content.contents.find((part) => part.uri === uri) ?? content.contents[0]

  if (!part || (part.mimeType !== undefined && !part.mimeType.startsWith("text/html"))) return undefined

  const ui = Option.getOrUndefined(decodeViewMeta(part._meta ?? {}))?.ui

  const csp = {
    connectDomains: sources(ui?.csp?.connectDomains),
    resourceDomains: sources(ui?.csp?.resourceDomains),
    frameDomains: sources(ui?.csp?.frameDomains),
    baseUriDomains: sources(ui?.csp?.baseUriDomains),
  }

  const permissions = FEATURES.flatMap(([key]) => (ui?.permissions?.[key] ? [key] : []))

  return {
    html: withPolicy(part.type === "text" ? part.text : decodeBase64(part.blob), policy(csp)),
    allow: FEATURES.flatMap(([key, feature]) => (permissions.includes(key) ? [feature] : [])).join("; "),
    border: ui?.prefersBorder !== false,
    csp,
    permissions,
  }
}

/** The result a view reads in `ui/notifications/tool-result`, rebuilt from the call's text and metadata. */
export function mcpAppToolResult(call: McpAppCall, output: string | undefined) {
  return {
    content: output ? [{ type: "text", text: output }] : [],
    structuredContent: call.structuredContent,
    _meta: call.meta,
  }
}

/**
 * Answers a view's JSON-RPC messages, which arrive through `postMessage` from its frame. Requests are answered through
 * `post`; once the view says it is initialized, it gets the call's input and result, as the extension requires.
 */
export function createMcpAppBridge(input: {
  readonly host: McpAppHost
  readonly document: McpAppDocument
  readonly post: (message: McpAppOutgoing) => void
  readonly toolInput: ToolProps["input"]
  readonly toolResult: ReturnType<typeof mcpAppToolResult>
}) {
  const request = async (message: McpAppMessage) => {
    const method = message.method
    const params = message.params

    if (method === "ui/initialize")
      return {
        protocolVersion: Option.getOrUndefined(decodeInitialize(params))?.protocolVersion ?? MCP_APP_PROTOCOL,
        hostInfo: { name: "opencode", version: input.host.version },
        hostCapabilities: {
          openLinks: {},
          serverTools: {},
          serverResources: {},
          logging: {},
          sandbox: {
            csp: input.document.csp,
            permissions: Object.fromEntries(input.document.permissions.map((key) => [key, {}])),
          },
        },
        hostContext: {
          ...input.host.context(),
          displayMode: "inline",
          availableDisplayModes: ["inline"],
          containerDimensions: { maxHeight: MCP_APP_MAX_HEIGHT },
          platform: "desktop",
        },
      }

    if (method === "ping") return {}

    if (method === "tools/call") {
      const call = Option.getOrThrowWith(decodeToolCall(params), () => invalid("tools/call needs a tool name"))

      return input.host.call(call.name, call.arguments ?? {})
    }

    if (method === "resources/read") {
      const read = Option.getOrThrowWith(decodeRead(params), () => invalid("resources/read needs a uri"))
      const content = await input.host.read(read.uri)

      return { contents: content.contents.map(({ type: _, ...part }) => part) }
    }

    if (method === "ui/open-link") {
      const url = URL.parse(Option.getOrUndefined(decodeLink(params))?.url ?? "")

      if (!url || !LINK_PROTOCOLS.has(url.protocol)) throw invalid("Invalid URL")

      input.host.openLink(url.href)

      return {}
    }

    if (method === "ui/request-display-mode") return { mode: "inline" }

    // Messages and context updates from a view would reach the model unseen; OpenCode turns them down until the
    // transcript can show them.
    if (method === "ui/message" || method === "ui/update-model-context")
      throw new McpAppRpcError(-32000, "OpenCode does not accept this from MCP Apps yet")

    throw new McpAppRpcError(-32601, `Method not found: ${method}`)
  }

  return {
    receive(message: McpAppMessage) {
      const id = message.id

      if (id === undefined) {
        if (message.method === "ui/notifications/initialized") {
          input.post({ jsonrpc: "2.0", method: "ui/notifications/tool-input", params: { arguments: input.toolInput } })
          input.post({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: input.toolResult })

          return
        }

        if (message.method === "ui/notifications/size-changed")
          Option.map(decodeSize(message.params), (size) => input.host.resize(size.height))

        return
      }

      return Promise.try(() => request(message)).then(
        (result) => input.post({ jsonrpc: "2.0", id, result }),
        (error) =>
          input.post({
            jsonrpc: "2.0",
            id,
            error: {
              code: error instanceof McpAppRpcError ? error.code : -32000,
              message: mcpAppErrorMessage(error),
            },
          }),
      )
    },
    /** Tells the view what changed around it, such as the theme. */
    contextChanged(context: Partial<McpAppHostContext>) {
      input.post({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: context })
    },
    /** Tells the view it is about to go; the frame does not wait for its answer. */
    teardown() {
      input.post({ jsonrpc: "2.0", id: "teardown", method: "ui/resource-teardown", params: { reason: "unmounted" } })
    },
  }
}

class McpAppRpcError extends Error {
  constructor(
    readonly code: number,
    message: string,
  ) {
    super(message)
  }
}

const invalid = (message: string) => new McpAppRpcError(-32602, message)

const LINK_PROTOCOLS = new Set(["http:", "https:", "mailto:"])

const FEATURES = [
  ["camera", "camera"],
  ["microphone", "microphone"],
  ["geolocation", "geolocation"],
  ["clipboardWrite", "clipboard-write"],
] as const

// An origin a server may declare, optionally with a wildcard subdomain or port; anything else could break out of its
// CSP directive.
const SOURCE = /^(?:https?|wss?):\/\/(?:\*\.)?[a-z0-9-]+(?:\.[a-z0-9-]+)*(?::(?:\d+|\*))?(?:\/[\w\-./~%]*)?$/i

function sources(values: readonly string[] | undefined) {
  return (values ?? []).filter((value) => SOURCE.test(value))
}

/**
 * The CSP for a view: what MCP Apps' reference host allows. Code may run however the view bundles it (eval, blob: and
 * data: scripts, blob: workers for WebGL apps), but the network, nested frames, plugins and form submissions stay closed
 * unless the server declared their origins.
 */
export function policy(csp: McpAppCsp) {
  const resources = csp.resourceDomains.join(" ")
  const directive = (name: string, values: string) => `${name} ${values}`.trim()

  return [
    "default-src 'none'",
    directive("script-src", `'self' 'unsafe-inline' 'unsafe-eval' blob: data: ${resources}`),
    directive("style-src", `'self' 'unsafe-inline' blob: data: ${resources}`),
    directive("img-src", `'self' data: blob: ${resources}`),
    directive("font-src", `'self' data: blob: ${resources}`),
    directive("media-src", `'self' data: blob: ${resources}`),
    directive("worker-src", `'self' blob: ${resources}`),
    directive("connect-src", csp.connectDomains.join(" ") || "'none'"),
    directive("frame-src", csp.frameDomains.join(" ") || "'none'"),
    "object-src 'none'",
    // The frame allows forms for views that handle their own submit; nothing may submit anywhere.
    "form-action 'none'",
    directive("base-uri", csp.baseUriDomains.join(" ") || "'self'"),
  ].join("; ")
}

/**
 * Puts the CSP first in the document, after any doctype. The parser moves a leading `<meta>` into the head it implies,
 * ahead of every script, so markup before the document's own `<head>` (or a `<head>` in a comment) cannot run first.
 */
export function withPolicy(html: string, policy: string) {
  const doctype = /^\s*<!doctype[^>]*>/i.exec(html)

  return insert(
    html,
    doctype ? doctype[0].length : 0,
    `<meta http-equiv="Content-Security-Policy" content="${policy}">`,
  )
}

function insert(text: string, index: number, value: string) {
  return text.slice(0, index) + value + text.slice(index)
}

function decodeBase64(value: string) {
  return new TextDecoder().decode(Uint8Array.from(atob(value), (char) => char.charCodeAt(0)))
}

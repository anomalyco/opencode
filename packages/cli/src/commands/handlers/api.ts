import { EOL } from "node:os"
import { Effect, Option } from "effect"
import { Commands } from "../commands"
import { Runtime } from "../../framework/runtime"
import { Service, type Endpoint } from "@opencode/client/effect/service"
import { ServerConnection } from "../../services/server-connection"

const methods = new Set(["delete", "get", "head", "options", "patch", "post", "put"])

type Operation = {
  operationId?: string
}

type OpenApi = {
  paths?: Record<string, Record<string, Operation>>
}

export default Runtime.handler(
  Commands.commands.api,
  Effect.fn("cli.api")(function* (input) {
    const server = yield* ServerConnection.resolve({
      mismatch: "ignore",
    })
    const endpoint = server.endpoint
    const params = Option.getOrElse(input.param, () => ({}))
    const request = yield* resolveRequest(endpoint, input.request, params)
    const headers = new Headers(Service.headers(endpoint))
    for (const header of input.header) {
      const index = header.indexOf(":")
      if (index < 1) return yield* Effect.fail(new Error(`Invalid header, expected name:value: ${header}`))
      headers.set(header.slice(0, index).trim(), header.slice(index + 1).trim())
    }
    const body = Option.getOrUndefined(input.data)
    if (body !== undefined && !headers.has("content-type")) headers.set("content-type", "application/json")

    const response = yield* Effect.tryPromise(() =>
      fetch(new URL(request.path, endpoint.url), {
        method: request.method,
        headers,
        body,
      }),
    )
    yield* Effect.promise(() => writeBody(response.body, process.stdout, process.stdout.isTTY === true))
    if (!response.ok) {
      process.stderr.write(`HTTP ${response.status} ${response.statusText}${EOL}`)
      process.exitCode = 1
    }
  }),
)

// Write each chunk as it arrives so streaming responses such as `/api/event` show up before they end. A stream like that
// never ends on its own, so stop reading once the output closes (`| head -1`). A missing final newline is only added for a
// terminal, so output redirected to a file or pipe (e.g. a `/api/fs/read` download) is written byte for byte.
export async function writeBody(
  body: ReadableStream<Uint8Array> | null,
  output: NodeJS.WritableStream,
  newline = true,
) {
  if (!body) return
  const reader = body.getReader()
  const stop = () => void reader.cancel().catch(() => {})
  output.once("error", stop).once("close", stop)
  let last: number | undefined
  while (true) {
    const result = await reader.read()
    if (result.done) break
    if (result.value.length === 0) continue
    output.write(result.value)
    last = result.value[result.value.length - 1]
  }
  output.off("error", stop).off("close", stop)
  if (newline && last !== undefined && last !== 0x0a && output.writable) output.write(EOL)
}

export function resolveOperation(spec: OpenApi, operationID: string, params: Record<string, string>) {
  for (const [path, operations] of Object.entries(spec.paths ?? {})) {
    for (const [method, operation] of Object.entries(operations)) {
      if (!methods.has(method) || operation.operationId !== operationID) continue
      return { method: method.toUpperCase(), path: interpolate(path, params) }
    }
  }
  throw new Error(`Operation not found: ${operationID}`)
}

export function rawRequest(input: readonly string[]) {
  if (input.length !== 2 || !methods.has(input[0].toLowerCase()) || !input[1].startsWith("/")) return
  return { method: input[0].toUpperCase(), path: input[1] }
}

export function resolveRequest(endpoint: Endpoint, input: readonly string[], params: Record<string, string>) {
  const raw = rawRequest(input)
  if (raw)
    return Effect.try({
      try: () => ({ method: raw.method, path: interpolate(raw.path, params) }),
      catch: (cause) => cause,
    })
  if (input.length !== 1) return Effect.fail(new Error("Expected an operation name or an HTTP method and path"))
  return Effect.tryPromise(async () => {
    const response = await fetch(new URL("/openapi.json", endpoint.url), { headers: Service.headers(endpoint) })
    if (!response.ok) throw new Error(`Failed to load OpenAPI document: HTTP ${response.status}`)
    return resolveOperation((await response.json()) as OpenApi, input[0], params)
  })
}

function interpolate(path: string, params: Record<string, string>) {
  const end = path.includes("?") ? path.indexOf("?") : path.length
  const used = new Set<string>()
  const pathname = path.slice(0, end).replaceAll(/\{([^}]+)\}/g, (_, name: string) => {
    const value = params[name]
    if (value === undefined) throw new Error(`Missing path parameter: ${name}`)
    used.add(name)
    return encodeURIComponent(value)
  })
  const extra = Object.entries(params).filter(([name]) => !used.has(name))
  // Parsing re-encodes the query string, so send it as typed when there is nothing to add.
  if (extra.length === 0) return pathname + path.slice(end)
  const query = new URLSearchParams(path.slice(end))
  extra.forEach(([name, value]) => query.set(name, value))
  return `${pathname}?${query}`
}

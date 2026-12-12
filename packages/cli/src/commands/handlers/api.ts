import { EOL } from "node:os"
import { Effect, Option } from "effect"
import { OpenCode } from "@opencode/client"
import { Commands } from "../commands"
import { Runtime } from "../../framework/runtime"
import { Service, type Endpoint } from "@opencode/client/effect/service"
import { ServerConnection } from "../../services/server-connection"
import { waitForReadiness } from "../../services/plugin-startup"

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

    const url = new URL(request.path, endpoint.url)
    if (request.method === "GET" && url.origin === new URL(endpoint.url).origin) {
      const { readinessFor } = yield* Effect.promise(() => import("@opencode/protocol/client"))
      const requirement = readinessFor(url.pathname)
      if (requirement) {
        const readinessHeaders = new Headers()
        for (const name of ["authorization", "x-opencode-directory"]) {
          const value = headers.get(name)
          if (value) readinessHeaders.set(name, value)
        }
        const client = OpenCode.make({ baseUrl: endpoint.url, headers: readinessHeaders })
        yield* waitForReadiness(client, requirement, url.searchParams.get("location[directory]") || undefined)
      }
    }

    const response = yield* Effect.tryPromise(() =>
      fetch(url, {
        method: request.method,
        headers,
        body,
      }),
    )
    yield* Effect.promise(() => writeBody(response.body, process.stdout))
    if (!response.ok) {
      process.stderr.write(`HTTP ${response.status} ${response.statusText}${EOL}`)
      process.exitCode = 1
    }
  }),
)

// Write each chunk as it arrives so streaming responses such as `/api/event` show up before they end. A stream like that
// never ends on its own, so stop reading once the output closes (`| head -1`).
export async function writeBody(body: ReadableStream<Uint8Array> | null, output: NodeJS.WritableStream) {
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
  if (last !== undefined && last !== 0x0a && output.writable) output.write(EOL)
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

function resolveRequest(endpoint: Endpoint, input: readonly string[], params: Record<string, string>) {
  const raw = rawRequest(input)
  if (raw) return Effect.succeed(raw)
  if (input.length !== 1) return Effect.fail(new Error("Expected an operation name or an HTTP method and path"))
  return Effect.tryPromise(async () => {
    const response = await fetch(new URL("/openapi.json", endpoint.url), { headers: Service.headers(endpoint) })
    if (!response.ok) throw new Error(`Failed to load OpenAPI document: HTTP ${response.status}`)
    return resolveOperation((await response.json()) as OpenApi, input[0], params)
  })
}

function interpolate(path: string, params: Record<string, string>) {
  const used = new Set<string>()
  const pathname = path.replaceAll(/\{([^}]+)\}/g, (_, name: string) => {
    const value = params[name]
    if (value === undefined) throw new Error(`Missing path parameter: ${name}`)
    used.add(name)
    return encodeURIComponent(value)
  })
  const query = new URLSearchParams(Object.entries(params).filter(([name]) => !used.has(name))).toString()
  return query ? `${pathname}?${query}` : pathname
}

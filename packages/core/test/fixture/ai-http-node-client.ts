// Bundled for Node by ai-http-node.test.ts and run with `node`, so #fetch-timeout resolves to the Node variant and
// requests go through Node's own fetch, as in a Node-hosted server.
import { createServer } from "node:http"
import type { AddressInfo } from "node:net"
import { Agent, setGlobalDispatcher, type Dispatcher } from "undici"
import { Effect, Layer } from "effect"
import { HttpClientRequest } from "effect/http"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { App } from "../../src/app"
import { AIHttpClient, aiHttpClient } from "../../src/effect/app-node-platform"

const pause = 2_000

// Stands in for an embedder's agent with undici's five-minute defaults, scaled down so the test stays fast.
let carried = 0
class Embedder extends Agent {
  override dispatch(options: Dispatcher.DispatchOptions, handler: Dispatcher.DispatchHandler) {
    carried++
    return super.dispatch(options, handler)
  }
}
setGlobalDispatcher(new Embedder({ headersTimeout: 500, bodyTimeout: 500 }))

const server = createServer((request, response) => {
  if (request.url === "/slow-headers") {
    setTimeout(() => response.end("headers"), pause)
    return
  }
  response.writeHead(200)
  response.write("chunk-")
  setTimeout(() => response.end("body"), pause)
})
await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve))
const origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`

const code = (error: unknown): string => {
  const cause = (error as { cause?: unknown }).cause
  if (cause === undefined) return (error as { code?: string }).code ?? String(error)
  return code(cause)
}

const result = await Effect.runPromise(
  Effect.gen(function* () {
    const http = yield* AIHttpClient
    const read = (path: string) =>
      http.execute(HttpClientRequest.get(origin + path)).pipe(
        Effect.flatMap((response) => response.text),
        Effect.catch((error) => Effect.succeed(code(error))),
      )
    return yield* Effect.all({ headers: read("/slow-headers"), body: read("/slow-body") }, { concurrency: 2 })
  }).pipe(
    Effect.provide(
      LayerNode.compile(aiHttpClient, {
        replacements: [App.node.replace(Layer.succeed(App.Service, App.make({ version: "1.2.3", channel: "latest" })))],
      }),
    ),
  ),
)
server.close()
console.log(JSON.stringify({ ...result, carried }))

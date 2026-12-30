// Every tool call a stdio MCP server answers must settle, however broken the answer is. Drives the real MCP client and
// stdio transport against a real server process whose replies can be malformed.
import path from "node:path"
import { assert, choice, host, test } from "@anomaly/tear/mbt"
import { McpClient } from "@opencode/core/mcp/client"
import { ConfigMCP } from "@opencode/schema/config/mcp"
import { Effect, Exit, Layer, ManagedRuntime, Scope } from "effect"
import { FetchHttpClient } from "effect/http"
import { hostEnvironmentLayer } from "../test/fixture/environment"

// Replies the client can use, and replies it can only report as lost.
const USABLE = ["clean", "logged", "printed"] as const
const LOST = ["nan", "null", "truncated"] as const
type Kind = (typeof USABLE)[number] | (typeof LOST)[number]
type Action = { readonly op: "call"; readonly kind: Kind }
type Reply = { readonly kind: Kind; readonly outcome: "ok" | "failed" | "hung" }

// The server answers within milliseconds; the default deadline for a call is 12 hours.
const HUNG = "2 seconds"
const SERVER = path.join(import.meta.dir, "../test/mcp/fixture/broken-stdio.ts")

const open = async () => {
  const runtime = ManagedRuntime.make(Layer.mergeAll(hostEnvironmentLayer, FetchHttpClient.layer))
  const scope = Effect.runSync(Scope.make())
  const connection = await runtime.runPromise(
    McpClient.connect({
      server: "broken",
      directory: import.meta.dir,
      target: {
        type: "local",
        command: process.execPath,
        args: [SERVER],
        config: new ConfigMCP.Local({ type: "local", command: [process.execPath, SERVER], protocol: "legacy" }),
      },
    }).pipe(Scope.provide(scope)),
  )
  return { runtime, scope, connection }
}

const app = host<Awaited<ReturnType<typeof open>>, Action, Reply, null>({
  open,
  close: async (app) => {
    await app.runtime.runPromise(Scope.close(app.scope, Exit.void))
    await app.runtime.dispose()
  },
  act: (app, action) =>
    app.runtime.runPromise(
      app.connection.callTool({ name: "reply", args: { kind: action.kind } }).pipe(
        Effect.as("ok" as const),
        Effect.timeoutOrElse({ duration: HUNG, orElse: () => Effect.succeed("hung" as const) }),
        Effect.orElseSucceed(() => "failed" as const),
        Effect.map((outcome) => ({ kind: action.kind, outcome })),
      ),
    ),
  observe: () => null,
})

export default test<Action, undefined, { app: typeof app }>({
  id: "mcp-replies-simple",
  description: "every tool call a stdio MCP server answers settles, however broken the answer is",
  maxSteps: 12,
  concurrency: 2,
  hosts: { app },
  choices: () => [...USABLE, ...LOST].map((kind) => choice<Action>({ op: "call", kind })),
  act: (w, action) => {
    w.hosts.app.send(action)
  },
  reply: (_w, _sent, raw) => {
    const reply = raw as Reply
    assert(reply.outcome !== "hung", "mcp.answered-call-settles", `no result for a ${reply.kind} reply`)
    assert(
      reply.outcome === (USABLE.some((kind) => kind === reply.kind) ? "ok" : "failed"),
      "mcp.reply-outcome",
      `${reply.kind}: ${reply.outcome}`,
    )
  },
})

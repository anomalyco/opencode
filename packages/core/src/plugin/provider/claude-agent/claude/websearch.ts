export * as ClaudeWebSearch from "./websearch.js"

import type { Client } from "@modelcontextprotocol/client"
import type { WebSearch } from "@opencode/plugin/effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Global } from "@opencode/util/global"
import { type Cause, Context, Effect, Layer, RcMap, Schema } from "effect"
import { mkdir } from "node:fs/promises"
import path from "node:path"
import { WebSearchMcp } from "../../../websearch/mcp.js"
import type { ClaudeIO } from "./io.js"
import { ClaudeProbe } from "./probe.js"
import { ClaudeQueryOptions } from "./query-options.js"

// What Claude Code's WebSearch returns: lists of links, with Claude's notes on them as plain strings
const Output = Schema.Struct({
  results: Schema.Array(
    Schema.Union([
      Schema.String,
      Schema.Struct({ content: Schema.Array(Schema.Struct({ title: Schema.String, url: Schema.String })) }),
    ]),
  ),
})
const decodeOutput = Schema.decodeUnknownEffect(Schema.fromJsonString(Output))

// Searches share a claude only when all of this matches
interface Launch {
  readonly executable: string
  readonly io: ClaudeIO.Interface
  readonly connection?: Readonly<Record<string, string>>
}

interface Shared {
  readonly client: Client
  readonly drop: Effect.Effect<void>
}

export interface Interface {
  readonly search: (launch: Launch, query: string) => Effect.Effect<WebSearch.Result[], unknown>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ClaudeWebSearch") {}

// Global, so every Location shares one claude. Starting one per search uses far more CPU and memory.
const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const clients: RcMap.RcMap<Launch, Shared, Error | Cause.UnknownError> = yield* RcMap.make({
      lookup: Effect.fnUntraced(function* (launch: Launch) {
        const { Client } = yield* Effect.promise(() => import("@modelcontextprotocol/client"))
        const client = new Client({ name: "opencode", version: "1" })
        const dropped = { value: false }
        // Runs once while this entry is still live, so a delayed close never drops a replacement
        const drop = Effect.suspend(() => {
          if (dropped.value) return Effect.void
          dropped.value = true
          return RcMap.invalidate(clients, launch)
        })
        client.onclose = () => {
          if (!dropped.value) Effect.runFork(drop)
        }
        yield* Effect.addFinalizer(() =>
          Effect.suspend(() => {
            dropped.value = true
            client.onclose = undefined
            return Effect.tryPromise(() => client.close()).pipe(Effect.ignore)
          }),
        )
        // Interruptible so opencode can quit while starting; drop in a detached fiber so invalidation
        // cannot deadlock waiting for this lookup fiber when all waiters have already canceled.
        yield* Effect.tryPromise(async (signal) => {
          const connection = await transport(launch)
          if (signal.aborted) {
            await connection.close().catch(() => {})
            throw signal.reason ?? new Error("Claude startup aborted")
          }
          await client.connect(connection, { signal })
        }).pipe(
          Effect.timeoutOrElse({
            duration: "1 minute",
            orElse: () => Effect.fail(new Error("Claude did not start within a minute")),
          }),
          Effect.onError(() => Effect.forkDetach(drop, { startImmediately: true })),
        )
        return { client, drop }
      }),
      idleTimeToLive: "5 minutes",
    })

    return Service.of({
      search: Effect.fn("ClaudeWebSearch.search")(function* (launch: Launch, query: string) {
        const { client, drop } = yield* RcMap.get(clients, launch)
        // Sent without a `mode`, which gets the extended search. The standard one is no faster and misses recent pages.
        const reply = yield* Effect.tryPromise((signal) =>
          client.callTool({ name: "WebSearch", arguments: { query } }, { signal }),
        ).pipe(
          // opencode sets no limit on a search provider, so a stuck claude would hold the tool call forever
          Effect.timeoutOrElse({
            duration: "1 minute",
            orElse: () => Effect.fail(new Error("Claude did not finish the web search within a minute")),
          }),
          // The next search starts a new claude, in case this one is stuck. Searches still running on it can finish.
          Effect.tapError(() => drop),
        )
        const text = reply.content.flatMap((item) => (item.type === "text" ? [item.text] : [])).join("\n")
        if (reply.isError)
          return yield* new WebSearchMcp.ToolError({
            message: text.includes("Please run /login")
              ? ClaudeProbe.loginMessage(launch.connection?.CLAUDE_CONFIG_DIR)
              : text,
          })
        return results(yield* decodeOutput(text))
      }, Effect.scoped),
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [] })

async function transport(launch: Launch) {
  // Claude Code lists every file under its working directory on startup, so searches get one that stays empty
  const cwd = path.join(Global.Path.cache, "claude-websearch")
  await mkdir(cwd, { recursive: true })
  const env = Object.entries({
    ...ClaudeQueryOptions.base(launch).env,
    // WebSearch returns page contents encrypted, so a model has to read them. The cheapest one is enough.
    ANTHROPIC_MODEL: "haiku",
  }).filter((entry): entry is [string, string] => entry[1] !== undefined)
  return launch.io.transport({
    command: launch.executable,
    // No settings files, because one can replace the model
    args: ["--setting-sources=", "mcp", "serve"],
    cwd,
    env: Object.fromEntries(env),
    stderr: "ignore",
  })
}

function results(output: typeof Output.Type): WebSearch.Result[] {
  const found: WebSearch.Result[] = output.results.flatMap((item) =>
    typeof item === "string" ? [] : item.content.map((link) => ({ url: link.url, title: link.title, time: {} })),
  )
  const summary = output.results
    .flatMap((item) => (typeof item === "string" ? [item.trim()] : []))
    .filter(Boolean)
    .join("\n\n")
  const first = found[0]
  if (!summary || !first) return found
  // opencode lists results without a field for the whole search, so the summary rides on the first one, which says so
  found[0] = {
    ...first,
    title: `Summary of all results below, written by Claude (top source: ${first.title})`,
    content: summary,
  }
  return found
}

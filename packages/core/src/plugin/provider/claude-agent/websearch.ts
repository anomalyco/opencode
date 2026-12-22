export * as ClaudeWebSearchProvider from "./websearch.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Option, Stream } from "effect"
import { WebSearch } from "../../../websearch.js"
import { ClaudeAccounts } from "./claude/accounts.js"
import type { ClaudeIO } from "./claude/io.js"
import { ClaudeQueryOptions } from "./claude/query-options.js"
import { ClaudeWebSearch } from "./claude/websearch.js"
import { ClaudeProvider } from "./provider.js"

export const register = Effect.fn("ClaudeWebSearchProvider.register")(function* (ctx: Context, io: ClaudeIO.Interface) {
  const state = { connected: (yield* ctx.integration.connection.active(ClaudeProvider.ID)) !== undefined }

  const websearch = yield* WebSearch.Service
  yield* websearch.transform((editor) => {
    if (!state.connected) return
    editor.add({
      id: WebSearch.ID.make(ClaudeProvider.ID),
      name: "Claude Agent",
      // Searches count toward the user's Claude plan, so they pick it in their config
      manual: true,
      execute: (input) => search(ctx, io, input.query),
    })
  })

  yield* ctx.event.subscribe({ types: ["credential.switched"] }).pipe(
    Stream.filter((event) => String(event.data.integrationID) === ClaudeProvider.ID),
    Stream.runForEach(() =>
      Effect.gen(function* () {
        state.connected = (yield* ctx.integration.connection.active(ClaudeProvider.ID)) !== undefined
        yield* ctx.websearch.reload()
      }),
    ),
    Effect.forkScoped({ startImmediately: true }),
  )
})

const search = Effect.fn("ClaudeWebSearchProvider.search")(function* (
  ctx: Context,
  io: ClaudeIO.Interface,
  query: string,
) {
  const executable = io.which()
  if (!executable) return yield* Effect.fail(new Error("Install Claude Code and run `claude auth login` first"))
  const provider = Option.getOrUndefined(yield* ctx.provider.get({ providerID: ClaudeProvider.ID }).pipe(Effect.option))
  const connection = ClaudeQueryOptions.connectionEnv({
    settings: provider?.data.settings,
    headers: provider?.data.headers,
    body: provider?.data.body,
  })
  // Chats move to the next account folder when a plan limit refuses them, and the search follows them there
  const last = yield* ctx.storage.get(ClaudeAccounts.LAST)
  const dir = ClaudeQueryOptions.configDirs(provider?.data.settings?.configDir).find((dir) => dir === last)
  return yield* ClaudeWebSearch.search({
    executable,
    io,
    connection: ClaudeQueryOptions.withoutDefaultFolder(
      dir ? { ...connection, CLAUDE_CONFIG_DIR: dir } : connection,
      io,
    ),
    query,
  })
})

import { isDeepStrictEqual } from "node:util"
import type { SessionUpdate } from "@agentclientprotocol/sdk"
import type { OpenCodeClient } from "@opencode/client/effect"
import type { Session } from "@opencode/schema/session"
import { TokenUsage } from "@opencode/schema/token-usage"
import { Cause, Effect, Option, Ref, Semaphore, Stream } from "effect"
import { findModel, type ACPCatalog } from "./catalog"
import { ACPClient } from "./client"
import { currentModel, type Selection } from "./config-option"
import type { ACPConnection } from "./connection"
import type { ACPError } from "./error"

export function usageReporter(
  input: { client: OpenCodeClient; connection: ACPConnection.Interface; catalog: ACPCatalog.Interface },
  session: Session.Info,
  cwd: string,
  selection: Ref.Ref<Selection>,
) {
  // A prompt can start while the post-attach history and cost reads are still in flight.
  const lock = Semaphore.makeUnsafe(1)
  let previous: Extract<SessionUpdate, { sessionUpdate: "usage_update" }> | undefined
  return Effect.fn("cli.acp.usage")(
    function* (source: "new" | "restore" | TokenUsage.Info, ifChanged = false) {
      const catalog = yield* input.catalog.get(cwd)
      const size = findModel(catalog.models, currentModel(catalog, yield* Ref.get(selection)))?.limit.context
      if (!size) return
      const [used, root, descendants] = yield* Effect.all(
        [
          source === "restore"
            ? lastUsage(input.client, session.id)
            : Effect.succeed(source === "new" ? 0 : TokenUsage.total(source)),
          typeof source === "string"
            ? Effect.succeed(session.cost)
            : input.client.session.get({ sessionID: session.id }).pipe(Effect.map((info) => info.cost)),
          // Subagents record spend on their own sessions. A newly created session has no descendants.
          source === "new" ? Effect.succeed(0) : subagentCost(input.client, session.id),
        ],
        { concurrency: "unbounded" },
      )
      const update = {
        sessionUpdate: "usage_update",
        used,
        size,
        cost: { amount: root + descendants, currency: "USD" },
      } as const
      if (ifChanged && isDeepStrictEqual(previous, update)) return
      yield* input.connection.sessionUpdate({ sessionId: session.id, update })
      previous = update
    },
    lock.withPermit,
    Effect.catchCause((cause) =>
      Cause.hasInterruptsOnly(cause) ? Effect.void : Effect.logWarning("ACP usage update failed", cause),
    ),
  )
}

function lastUsage(client: OpenCodeClient, sessionID: Session.ID) {
  return Stream.paginate(undefined, (cursor: string | undefined) =>
    client.message
      .list({ sessionID, type: "assistant", limit: cursor ? 20 : 1, ...(cursor ? { cursor } : { order: "desc" }) })
      .pipe(Effect.map((page) => [page.data, Option.fromNullishOr(page.cursor.next)] as const)),
  ).pipe(
    Stream.map((message) => (message.type === "assistant" ? message.tokens : undefined)),
    Stream.filter((tokens) => tokens !== undefined),
    Stream.runHead,
    Effect.map(Option.match({ onNone: () => 0, onSome: TokenUsage.total })),
  )
}

function subagentCost(client: OpenCodeClient, sessionID: Session.ID): Effect.Effect<number, ACPError.Error> {
  return Stream.paginate(undefined, (cursor: Session.ListCursor | undefined) =>
    client.session.list(cursor ? { cursor, limit: 100 } : { parentID: sessionID, limit: 100 }).pipe(
      Effect.catch(ACPClient.classify),
      Effect.map((page) => [page.data, Option.fromNullishOr(page.cursor.next)] as const),
    ),
  ).pipe(
    Stream.mapEffect((child) => subagentCost(client, child.id).pipe(Effect.map((cost) => child.cost + cost)), {
      concurrency: 4,
    }),
    Stream.runFold(
      () => 0,
      (total, cost) => total + cost,
    ),
  )
}

import { expect } from "bun:test"
import { Agent } from "@opencode/schema/agent"
import { Model } from "@opencode/schema/model"
import { Money } from "@opencode/schema/money"
import { Project } from "@opencode/schema/project"
import { Provider } from "@opencode/schema/provider"
import { Session } from "@opencode/schema/session"
import { SessionEvent } from "@opencode/schema/session-event"
import { SessionMessage } from "@opencode/schema/session-message"
import { SessionStats } from "@opencode/schema/session-stats"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { Context, DateTime, Effect, Schema } from "effect"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const StatsResponse = Schema.Struct({ data: Schema.toEncoded(SessionStats.Info) })
const encodeMessage = Schema.encodeSync(SessionMessage.Info)

it.live("treats an empty project query parameter like omitted while preserving valid project filtering", () =>
  Effect.gen(function* () {
    const server = yield* ServerFetch.makeWithContext({
      app: { version: "test" },
      database: { path: ":memory:" },
      events: { persist: true },
      fs: { filewatcher: false },
      models: { fetch: false },
    })
    const db = Context.get(server.context, Database.Service).db
    const bus = Context.get(server.context, Bus.Service)

    const projectID = Project.ID.make("stats-http-project")
    const otherProjectID = Project.ID.make("stats-http-other")
    const sessionID = Session.ID.make("ses_stats_http_main")
    const otherSessionID = Session.ID.make("ses_stats_http_other")

    yield* db
      .insert(ProjectTable)
      .values([
        { id: projectID, worktree: AbsolutePath.make("/stats"), name: "stats", sandboxes: [] },
        { id: otherProjectID, worktree: AbsolutePath.make("/other"), name: "other", sandboxes: [] },
      ])
      .run()
      .pipe(Effect.orDie)
    yield* db
      .insert(SessionTable)
      .values([
        { id: sessionID, project_id: projectID, slug: "main", directory: "/stats", version: "test" },
        { id: otherSessionID, project_id: otherProjectID, slug: "other", directory: "/other", version: "test" },
      ])
      .run()
      .pipe(Effect.orDie)

    const now = Date.now()
    const otherCreated = now - 2 * 86_400_000
    const projectCreated = now - 86_400_000

    yield* db
      .insert(SessionMessageTable)
      .values([
        messageRow(sessionID, 1, assistant("msg_http_main", projectCreated, "sonnet", 1)),
        messageRow(otherSessionID, 1, assistant("msg_http_other", otherCreated, "other", 2)),
      ])
      .run()
      .pipe(Effect.orDie)

    yield* bus.publish(SessionEvent.UsageRecorded, {
      sessionID,
      source: "compaction",
      cost: Money.USD.make(0.25),
      tokens: { input: 2, output: 1, reasoning: 0, cache: { read: 0, write: 0 } },
    })
    yield* bus.publish(SessionEvent.UsageRecorded, {
      sessionID: otherSessionID,
      source: "compaction",
      cost: Money.USD.make(0.75),
      tokens: { input: 5, output: 3, reasoning: 0, cache: { read: 0, write: 0 } },
    })

    const to = Date.now() + 60_000
    const getStats = (query: string) =>
      Effect.promise(async () => {
        const response = await server.handler(
          new Request(`http://opencode.local/api/experimental/session/stats?${query}`),
        )
        expect(response.status).toBe(200)
        return Schema.decodeUnknownSync(StatsResponse)(await response.json()).data
      })

    const omitted = yield* getStats(`to=${to}&timezone=UTC&tools=detail`)
    const empty = yield* getStats(`project=&to=${to}&timezone=UTC&tools=detail`)
    expect(empty).toEqual(omitted)
    expect(empty.range.from).toBe(otherCreated)
    expect(empty.sessions).toBe(2)
    expect(empty.steps).toBe(2)
    expect(empty.cost).toBe(5.5)
    expect(empty.tokens).toEqual({ input: 37, output: 19, reasoning: 6, cache: { read: 12, write: 3 } })

    const omittedBounded = yield* getStats(`from=${otherCreated}&to=${to}&timezone=UTC&tools=summary`)
    const emptyBounded = yield* getStats(`project=&from=${otherCreated}&to=${to}&timezone=UTC&tools=summary`)
    expect(emptyBounded).toEqual(omittedBounded)

    const filtered = yield* getStats(`project=${projectID}&to=${to}&timezone=UTC&tools=detail`)
    expect(filtered.range.from).toBe(projectCreated)
    expect(filtered.sessions).toBe(1)
    expect(filtered.steps).toBe(1)
    expect(filtered.cost).toBe(1.75)
    expect(filtered.tokens).toEqual({ input: 12, output: 6, reasoning: 2, cache: { read: 4, write: 1 } })
    expect(filtered.models.map((item) => item.model.id)).toEqual(["sonnet"])
  }).pipe(Effect.scoped),
)

function assistant(id: string, created: number, model: string, scale: number) {
  return SessionMessage.Assistant.make({
    id: SessionMessage.ID.make(id),
    type: "assistant",
    agent: Agent.ID.make("build"),
    model: { id: Model.ID.make(model), providerID: Provider.ID.make("anthropic") },
    content: [],
    cost: Money.USD.make(1.5 * scale),
    tokens: { input: 10 * scale, output: 5 * scale, reasoning: 2 * scale, cache: { read: 4 * scale, write: scale } },
    time: { created: DateTime.makeUnsafe(created), completed: DateTime.makeUnsafe(created + 1_000) },
  })
}

function messageRow(
  sessionID: Session.ID,
  seq: number,
  message: SessionMessage.Info,
): typeof SessionMessageTable.$inferInsert {
  const encoded = encodeMessage(message)
  const { id, type, ...data } = encoded
  return { id: SessionMessage.ID.make(id), session_id: sessionID, type, seq, time_created: encoded.time.created, data }
}

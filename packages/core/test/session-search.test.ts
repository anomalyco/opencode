import { describe, expect } from "bun:test"
import { eq } from "drizzle-orm"
import { DateTime, Effect, Schema } from "effect"
import { TestClock } from "effect/testing"
import { Agent } from "@opencode/core/agent"
import { Database } from "@opencode/core/database/database"
import { KVTable } from "@opencode/core/kv/sql"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Model } from "@opencode/core/model"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSearch } from "@opencode/core/session/search"
import { SessionSearchIndex } from "@opencode/core/session/search-index"
import { SessionMessageTable, SessionPartTable, SessionTable } from "@opencode/core/session/sql"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { testEffect } from "./lib/effect"

const it = testEffect(AppNodeBuilder.build(LayerNode.group([Database.node, SessionSearch.node])))

const encode = Schema.encodeSync(SessionMessage.Info)
const encodePart = Schema.encodeSync(SessionMessage.AssistantContent)
const model = { id: Model.ID.make("model"), providerID: Provider.ID.make("provider") }
const msg = (value: string) => SessionMessage.ID.make(`msg_${value}`)
const ses = (value: string) => Session.ID.make(`ses_${value}`)

const DAY = 86_400_000
const NOW = Date.parse("2026-11-20T12:00:00Z")

const user = (value: string, text: string, created = NOW) =>
  SessionMessage.User.make({ id: msg(value), type: "user", text, time: { created: DateTime.makeUnsafe(created) } })

const assistant = (value: string, content: SessionMessage.AssistantContent[], created = NOW) =>
  SessionMessage.Assistant.make({
    id: msg(value),
    type: "assistant",
    agent: Agent.defaultID,
    model,
    content,
    time: { created: DateTime.makeUnsafe(created), completed: DateTime.makeUnsafe(created) },
  })

const textPart = (value: string) => SessionMessage.AssistantText.make({ type: "text", text: value })

const toolPart = (id: string, name: string, input: Record<string, unknown>, output: string, isError = false) =>
  SessionMessage.AssistantTool.make({
    type: "tool",
    id,
    name,
    state: isError
      ? SessionMessage.ToolStateError.make({
          status: "error",
          input,
          error: { type: "unknown", message: output },
        })
      : SessionMessage.ToolStateCompleted.make({
          status: "completed",
          input,
          content: [{ type: "text", text: output }],
        }),
    time: { created: DateTime.makeUnsafe(NOW) },
  })

const setup = Effect.gen(function* () {
  yield* TestClock.setTime(NOW)
  const db = (yield* Database.Service).db
  const search = yield* SessionSearch.Service
  yield* db
    .insert(ProjectTable)
    .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
    .run()
    .pipe(Effect.orDie)

  const addSession = (input: {
    id: string
    title?: string | null
    directory?: string
    parentID?: string
    created?: number
    updated?: number
  }) =>
    db
      .insert(SessionTable)
      .values({
        id: ses(input.id),
        project_id: Project.ID.global,
        parent_id: input.parentID ? ses(input.parentID) : null,
        slug: input.id,
        directory: input.directory ?? "/project",
        title: input.title === undefined ? null : input.title,
        version: "test",
        time_created: input.created ?? NOW,
        time_updated: input.updated ?? input.created ?? NOW,
      })
      .run()
      .pipe(Effect.orDie)

  const addMessages = (sessionID: string, messages: SessionMessage.Info[], from = 1) =>
    Effect.forEach(messages, (message, index) => {
      const { id: _, type, ...data } = encode(message)
      const created = DateTime.toEpochMillis(message.time.created)
      return db
        .insert(SessionMessageTable)
        .values({
          id: message.id,
          session_id: ses(sessionID),
          type,
          seq: from + index,
          time_created: created,
          time_updated: created,
          data,
        })
        .run()
        .pipe(Effect.orDie)
    })

  const addParts = (sessionID: string, messageID: string, parts: SessionMessage.AssistantContent[]) =>
    db
      .insert(SessionPartTable)
      .values(
        parts.map((part, ordinal) => ({
          message_id: msg(messageID),
          session_id: ses(sessionID),
          ordinal,
          type: part.type,
          call_id: part.type === "tool" ? part.id : null,
          time_created: NOW,
          time_updated: NOW,
          data: encodePart(part),
        })),
      )
      .run()
      .pipe(Effect.orDie)

  const buildIndex = Effect.gen(function* () {
    yield* SessionSearchIndex.ensure(db)
    while (!(yield* SessionSearchIndex.buildChunk(db)).done) {}
  })

  return { db, search, addSession, addMessages, addParts, buildIndex }
})

describe("SessionSearch", () => {
  it.effect("fails with IndexUnavailableError when searching before the index exists, while listing still works", () =>
    Effect.gen(function* () {
      const { search, addSession } = yield* setup
      yield* addSession({ id: "a", title: "Alpha" })

      const listed = yield* search.search()
      expect(listed.items.map((item) => item.sessionID)).toEqual([ses("a")])
      expect(listed.next).toBeNull()
      expect(listed.partial).toBeUndefined()
      expect(Object.keys(listed)).toEqual(["next", "items"])

      const failed = yield* search.search({ query: "alpha" }).pipe(Effect.flip)
      expect(failed._tag).toBe("SessionSearch.IndexUnavailableError")
    }),
  )

  it.effect(
    "matches all words by default, caps 3 hits per session, and quotes operators and punctuation safely",
    () =>
      Effect.gen(function* () {
        const { search, addSession, addMessages, buildIndex } = yield* setup
        yield* addSession({ id: "a", title: "Walrus migration plan" })
        yield* addSession({ id: "b", title: "General notes" })
        yield* addMessages("a", [
          user("a1", "first walrus note"),
          user("a2", "second walrus note"),
          user("a3", "third walrus note"),
          user("a4", "fourth walrus note"),
        ])
        yield* addMessages("b", [
          user("b1", "mentions GLM-5.3 and decodeMessageRow rows once"),
          assistant("b2", [textPart("only walrus here")]),
          user("b3", "SQLite NOT NULL constraint failed on INSERT OR REPLACE for foo-bar"),
        ])
        yield* buildIndex

        // Plain multi-word queries require all terms in the same title or message.
        const allWords = yield* search.search({ query: "walrus migration" })
        expect(allWords.items.map((r) => r.sessionID)).toEqual([ses("a")])
        expect(allWords.items[0]?.matches).toHaveLength(1)
        expect(allWords.items[0]?.matches?.[0]).toMatchObject({ type: "title" })
        expect(allWords.items[0]?.matches?.[0]?.messageID).toBeUndefined()
        expect(allWords.items[0]?.created).toBeDefined()
        expect(allWords.next).toBeUndefined()
        expect(yield* search.search({ query: "walrus nonexistent" })).toEqual({ items: [] })

        // Ranks title first and caps 3 hits per session.
        const ranked = yield* search.search({ query: "walrus" })
        expect(ranked.items.map((r) => r.sessionID)).toEqual([ses("a"), ses("b")])
        expect(ranked.items[0]?.matches?.length).toBe(3)
        expect(ranked.items[0]?.matches?.[0]).toMatchObject({ type: "title" })

        // Explicit phrase & prefix syntax work.
        const phrase = yield* search.search({ query: '"walrus migration"' })
        expect(phrase.items.map((r) => r.sessionID)).toEqual([ses("a")])
        const prefix = yield* search.search({ query: "migrat*" })
        expect(prefix.items.map((r) => r.sessionID)).toEqual([ses("a")])
        expect((yield* search.search({ query: '"migrat"*' })).items.map((r) => r.sessionID)).toEqual([ses("a")])

        // Uppercase AND, OR, and NOT match as ordinary words instead of FTS5 operators.
        expect(yield* search.search({ query: "walrus OR migration" })).toEqual({ items: [] })
        expect(yield* search.search({ query: "walrus AND migration" })).toEqual({ items: [] })
        expect((yield* search.search({ query: "GLM-5.3 AND rows" })).items.map((r) => r.sessionID)).toEqual([ses("b")])
        expect((yield* search.search({ query: "NOT NULL" })).items.map((r) => r.sessionID)).toEqual([ses("b")])
        expect((yield* search.search({ query: "INSERT OR REPLACE" })).items.map((r) => r.sessionID)).toEqual([
          ses("b"),
        ])

        // Unclosed quotes and malformed FTS syntax neither throw nor widen into an OR match.
        expect((yield* search.search({ query: 'GLM-5.3 "rows' })).items.map((r) => r.sessionID)).toEqual([ses("b")])
        expect(yield* search.search({ query: '"unterminated AND (' })).toEqual({ items: [] })
        expect(yield* search.search({ query: 'GLM-5.3 OR "rows" NEAR(' })).toEqual({ items: [] })

        // Punctuated identifiers and stray wildcards are quoted safely.
        for (const query of ["GLM-5.3", "foo-bar", "foo*bar", "*foo", "foo**"]) {
          expect((yield* search.search({ query })).items.map((r) => r.sessionID)).toEqual([ses("b")])
        }

        // Punctuation-only, empty-quote, and wildcard-only queries return empty without error.
        expect(yield* search.search({ query: "  --  " })).toEqual({ items: [] })
        expect(yield* search.search({ query: '""' })).toEqual({ items: [] })
        expect(yield* search.search({ query: "***" })).toEqual({ items: [] })

        // NUL bytes act as separators instead of truncating FTS5 MATCH mid-quote.
        const nulPlain = yield* search.search({ query: "walrus\0migration" })
        expect(nulPlain.items.map((r) => r.sessionID)).toEqual([ses("a")])
        const nulQuoted = yield* search.search({ query: '"walrus\0"' })
        expect(nulQuoted.items.map((r) => r.sessionID)).toEqual([ses("a"), ses("b")])
        expect(yield* search.search({ query: "\0" })).toEqual({ items: [] })
      }),
  )

  it.effect(
    "folds accents on query and centers snippets on accented and stemmed matches while preserving original text",
    () =>
      Effect.gen(function* () {
        const { search, addSession, addMessages, buildIndex } = yield* setup
        const padding = "filler word ".repeat(60)
        yield* addSession({ id: "a", title: "Hóa đơn tháng này" })
        yield* addMessages("a", [
          user("a1", `${padding}Check Łódź Straße and hóa đơn details here.`),
          user("a2", `${padding}The worker runs every evening automatically.`),
        ])
        yield* buildIndex

        const viet = yield* search.search({ query: "hoa don" })
        const msgMatch = viet.items[0]?.matches?.find((m) => m.messageID === msg("a1"))
        expect(msgMatch?.snippet).toContain("hóa đơn")
        expect(msgMatch?.snippet.startsWith("…")).toBe(true)

        const german = yield* search.search({ query: "strasse" })
        expect(german.items[0]?.matches?.[0]?.snippet).toContain("Straße")

        // Query "running" matches "runs" via Porter stemmer and snippet centers on "runs".
        const stemmed = yield* search.search({ query: "running" })
        expect(stemmed.items[0]?.matches?.[0]?.messageID).toBe(msg("a2"))
        expect(stemmed.items[0]?.matches?.[0]?.snippet).toContain("runs every evening")
      }),
  )

  it.effect("filters by directory prefix, sessionID and subagents, and pages listings", () =>
    Effect.gen(function* () {
      const { search, addSession, addMessages, buildIndex } = yield* setup
      yield* addSession({
        id: "old",
        title: "Old narwhal",
        directory: "/work/app",
        created: NOW - 20 * DAY,
        updated: NOW - 15 * DAY,
      })
      yield* addSession({
        id: "sub",
        title: "Sub narwhal",
        directory: "/work/app/pkg",
        created: NOW - 3 * DAY,
        updated: NOW - 2 * DAY,
      })
      yield* addSession({
        id: "other",
        title: "Other narwhal",
        directory: "/work/app_2",
        created: NOW - DAY,
        updated: NOW - DAY,
      })
      yield* addSession({
        id: "child",
        title: "Child narwhal",
        directory: "/work/app",
        parentID: "sub",
        created: NOW - DAY,
        updated: NOW,
      })
      yield* addMessages("sub", [user("s1", "narwhal body", NOW - 2 * DAY)])
      yield* buildIndex

      // Listing excludes children by default and matches directory + subdirectory without matching app_2.
      const dirList = yield* search.search({ directory: "/work/app/" })
      expect(dirList.items.map((s) => s.sessionID)).toEqual([ses("sub"), ses("old")])
      expect(dirList.items[0]?.matches).toBeUndefined()

      // Listing pagination works.
      const page1 = yield* search.search({ limit: 2, offset: 0 })
      expect(page1.items.map((s) => s.sessionID)).toEqual([ses("other"), ses("sub")])
      expect(page1.next).toBe(2)
      const page2 = yield* search.search({ limit: 2, offset: 2 })
      expect(page2.items.map((s) => s.sessionID)).toEqual([ses("old")])
      expect(page2.next).toBeNull()

      // Search includes subagent sessions by default; subagents: false hides them.
      const withChildren = yield* search.search({ query: "narwhal", directory: "/work/app" })
      expect(withChildren.items.map((r) => r.sessionID).toSorted()).toEqual([ses("child"), ses("old"), ses("sub")])
      const noChildren = yield* search.search({ query: "narwhal", directory: "/work/app", subagents: false })
      expect(noChildren.items.map((r) => r.sessionID).toSorted()).toEqual([ses("old"), ses("sub")])

      // sessionID restricts to one session (even a child).
      const scoped = yield* search.search({ query: "narwhal", sessionID: ses("child") })
      expect(scoped.items.map((r) => r.sessionID)).toEqual([ses("child")])
    }),
  )

  it.effect("hides /btw side threads from search and listing unless targeted by sessionID", () =>
    Effect.gen(function* () {
      const { db, search, addSession, addMessages, buildIndex } = yield* setup
      yield* addSession({ id: "main", title: "Main" })
      yield* addSession({ id: "side", title: "Side question" })
      yield* db
        .update(SessionTable)
        .set({ fork_session_id: ses("main"), metadata: { $opencode_experimental_side: true } })
        .where(eq(SessionTable.id, ses("side")))
        .run()
        .pipe(Effect.orDie)
      yield* addMessages("main", [user("m1", "quokka")])
      yield* addMessages("side", [user("s1", "quokka")])
      yield* buildIndex

      expect((yield* search.search({})).items.map((item) => item.sessionID)).toEqual([ses("main")])
      expect((yield* search.search({ query: "quokka" })).items.map((item) => item.sessionID)).toEqual([ses("main")])
      expect(
        (yield* search.search({ query: "quokka", sessionID: ses("side") })).items.map((item) => item.sessionID),
      ).toEqual([ses("side")])
    }),
  )

  it.effect("matches exact directories and descendants across POSIX, Unicode, long, and Windows paths", () =>
    Effect.gen(function* () {
      const { search, addSession, buildIndex } = yield* setup
      // 79 bytes, well past Durable Objects SQLite's 50-byte LIKE pattern limit.
      const longDir = "/home/dev/.local/share/opencode/worktree/abc123/feature-directory-prefix-search"
      const posix = [
        { id: "root", directory: "/" },
        { id: "app", directory: "/work/app" },
        { id: "app-sub", directory: "/work/app/pkg" },
        { id: "app-dash", directory: "/work/app-2" },
        { id: "app-dot", directory: "/work/app.bak" },
        { id: "app-zero", directory: "/work/app0" },
        { id: "app-under", directory: "/work/app_2" },
        { id: "app-upper", directory: "/Work/App" },
        { id: "app-upper-sub", directory: "/Work/App/pkg" },
        { id: "wild", directory: "/work/my_app%1" },
        { id: "wild-sub", directory: "/work/my_app%1/pkg" },
        { id: "wild-other", directory: "/work/myXappY1/pkg" },
        { id: "unicode-sub", directory: "/work/café/🚀/pkg" },
        { id: "unicode-sib", directory: "/work/café/🚀0" },
        { id: "long", directory: longDir },
        { id: "long-sub", directory: `${longDir}/packages/core` },
        { id: "long-sib", directory: `${longDir}-2` },
      ]
      // directoryColumn stores Windows paths with forward slashes.
      const winDrives = [
        { id: "win-root", directory: "C:/" },
        { id: "win-app", directory: "C:/Users/dev/app" },
        { id: "win-sub", directory: "C:/Users/dev/app/pkg" },
        { id: "win-sib", directory: "C:/Users/dev/app0" },
        { id: "win-other", directory: "D:/other" },
      ]
      const unc = [
        { id: "unc-sub", directory: "//server/share/repo/pkg" },
        { id: "unc-sib", directory: "//server/share/repo0" },
      ]
      yield* Effect.forEach([...posix, ...winDrives, ...unc], (entry) =>
        addSession({ id: entry.id, title: "Narwhal", directory: entry.directory }),
      )
      yield* buildIndex

      const expectMatches = (directory: string, expected: string[]) =>
        Effect.gen(function* () {
          const want = expected.map(ses).toSorted()
          const listed = yield* search.search({ directory, limit: 100 })
          expect(listed.items.map((item) => item.sessionID).toSorted()).toEqual(want)
          const found = yield* search.search({ query: "narwhal", directory, limit: 20 })
          expect(found.items.map((item) => item.sessionID).toSorted()).toEqual(want)
        })

      yield* expectMatches("/work/app", ["app", "app-sub"])
      yield* expectMatches("/work/app/", ["app", "app-sub"])
      yield* expectMatches("/work/my_app%1", ["wild", "wild-sub"])
      yield* expectMatches("/work/café/🚀", ["unicode-sub"])
      yield* expectMatches(longDir, ["long", "long-sub"])
      yield* expectMatches("C:\\Users\\dev\\app\\", ["win-app", "win-sub"])
      yield* expectMatches("C:\\", ["win-root", "win-app", "win-sub", "win-sib"])
      yield* expectMatches("\\\\server\\share\\repo", ["unc-sub"])

      const posixIDs = posix.map((entry) => ses(entry.id))
      for (const directory of ["/", "///"]) {
        const listed = (yield* search.search({ directory, limit: 100 })).items.map((item) => item.sessionID)
        const found = (yield* search.search({ query: "narwhal", directory, limit: 20 })).items.map(
          (item) => item.sessionID,
        )
        for (const ids of [listed, found]) {
          expect(ids).toEqual(expect.arrayContaining(posixIDs))
          for (const entry of winDrives) expect(ids).not.toContain(ses(entry.id))
        }
      }
    }),
  )

  it.effect("limits results to one project unless sessionID or directory is set", () =>
    Effect.gen(function* () {
      const { db, search, addSession, buildIndex } = yield* setup
      const other = Project.ID.make("prj_other")
      yield* db
        .insert(ProjectTable)
        .values({ id: other, worktree: AbsolutePath.make("/other"), sandboxes: [] })
        .run()
        .pipe(Effect.orDie)
      yield* addSession({ id: "here", title: "Narwhal here" })
      yield* addSession({ id: "there", title: "Narwhal there", directory: "/other" })
      yield* db
        .update(SessionTable)
        .set({ project_id: other })
        .where(eq(SessionTable.id, ses("there")))
        .run()
        .pipe(Effect.orDie)
      yield* buildIndex

      const scoped = yield* search.search({ query: "narwhal", projectID: Project.ID.global })
      expect(scoped.items.map((r) => r.sessionID)).toEqual([ses("here")])
      const listed = yield* search.search({ projectID: Project.ID.global })
      expect(listed.items.map((s) => s.sessionID)).toEqual([ses("here")])
      const all = yield* search.search({ query: "narwhal" })
      expect(all.items.map((r) => r.sessionID).toSorted()).toEqual([ses("here"), ses("there")])
      const direct = yield* search.search({ query: "narwhal", projectID: Project.ID.global, sessionID: ses("there") })
      expect(direct.items.map((r) => r.sessionID)).toEqual([ses("there")])
      const byDirSearch = yield* search.search({ query: "narwhal", projectID: Project.ID.global, directory: "/other" })
      expect(byDirSearch.items.map((r) => r.sessionID)).toEqual([ses("there")])
      const byDirList = yield* search.search({ projectID: Project.ID.global, directory: "/other" })
      expect(byDirList.items.map((s) => s.sessionID)).toEqual([ses("there")])
    }),
  )

  it.effect("sorts by newest matching message time and uses session time_created for title hits", () =>
    Effect.gen(function* () {
      const { search, addSession, addMessages, buildIndex } = yield* setup
      yield* addSession({ id: "bumped", title: "Unrelated", created: NOW - 10 * DAY, updated: NOW })
      yield* addMessages("bumped", [user("m1", "pelican old hit", NOW - 10 * DAY)])
      yield* addSession({ id: "title", title: "Pelican title", created: NOW - 5 * DAY, updated: NOW - DAY })
      yield* addSession({ id: "fresh", title: "Notes", created: NOW - 8 * DAY, updated: NOW - 2 * DAY })
      yield* addMessages("fresh", [
        user("m2", "pelican earlier", NOW - 7 * DAY),
        user("m3", "pelican latest", NOW - 2 * DAY),
      ])
      yield* buildIndex

      const recent = yield* search.search({ query: "pelican", sort: "recent" })
      expect(recent.items.map((r) => r.sessionID)).toEqual([ses("fresh"), ses("title"), ses("bumped")])
      expect(recent.items[0]?.matches?.map((m) => m.messageID)).toEqual([msg("m3"), msg("m2")])

      const relevant = yield* search.search({ query: "pelican" })
      expect(relevant.items[0]?.sessionID).toBe(ses("title"))

      // Listing ignores sort and always orders by newest time_updated first.
      const listed = yield* search.search({ sort: "relevance" })
      expect(listed.items.map((s) => s.sessionID)).toEqual([ses("bumped"), ses("title"), ses("fresh")])
    }),
  )

  it.effect("filters search by match time and listing by time_updated with since and until", () =>
    Effect.gen(function* () {
      const { search, addSession, addMessages, buildIndex } = yield* setup
      yield* addSession({
        id: "early",
        title: "Early",
        created: Date.parse("2026-11-01T00:00:00Z"),
        updated: Date.parse("2026-11-01T10:00:00Z"),
      })
      yield* addMessages("early", [user("e1", "kestrel note", Date.parse("2026-11-01T08:00:00Z"))])
      yield* addSession({
        id: "day-end",
        title: "Day end",
        created: Date.parse("2026-11-02T00:00:00Z"),
        updated: Date.parse("2026-11-02T23:59:59.999Z"),
      })
      yield* addMessages("day-end", [user("d1", "kestrel note", Date.parse("2026-11-02T23:59:59.999Z"))])
      yield* addSession({
        id: "title-mid",
        title: "Kestrel roadmap",
        created: Date.parse("2026-11-02T12:00:00Z"),
        updated: Date.parse("2026-11-10T12:00:00Z"),
      })
      yield* addSession({
        id: "late",
        title: "Late",
        created: Date.parse("2026-11-03T00:00:00Z"),
        updated: Date.parse("2026-11-03T00:00:00Z"),
      })
      yield* addMessages("late", [user("l1", "kestrel note", Date.parse("2026-11-03T00:00:00Z"))])
      yield* buildIndex

      // Date-only until includes the full UTC day; title hit uses time_created, not time_updated.
      const day = yield* search.search({ query: "kestrel", since: "2026-11-02", until: "2026-11-02", sort: "recent" })
      expect(day.items.map((r) => r.sessionID)).toEqual([ses("day-end"), ses("title-mid")])

      // Full ISO timestamps, bare UTC timestamps, and explicit offsets.
      const exact = yield* search.search({
        query: "kestrel",
        since: "2026-11-02T12:00:00Z",
        until: "2026-11-02T23:59:59.000Z",
      })
      expect(exact.items.map((r) => r.sessionID)).toEqual([ses("title-mid")])
      const offset = yield* search.search({
        query: "kestrel",
        since: "2026-11-02T14:00:00+02:00",
        until: "2026-11-02T23:59:59",
      })
      expect(offset.items.map((r) => r.sessionID)).toEqual([ses("title-mid")])
      expect(
        (yield* search.search({ query: "kestrel", since: "2026-11-03T00:00:00Z" })).items.map((r) => r.sessionID),
      ).toEqual([ses("late")])
      expect((yield* search.search({ query: "kestrel", until: "2026-11-01" })).items.map((r) => r.sessionID)).toEqual([
        ses("early"),
      ])

      // Listing filters session time_updated.
      const listedDay = yield* search.search({ since: "2026-11-02", until: "2026-11-02" })
      expect(listedDay.items.map((s) => s.sessionID)).toEqual([ses("day-end")])
      const listedAfter = yield* search.search({ since: "2026-11-03T00:00:00Z" })
      expect(listedAfter.items.map((s) => s.sessionID)).toEqual([ses("title-mid"), ses("late")])
    }),
  )

  it.effect("rejects invalid since and until dates and inverted ranges", () =>
    Effect.gen(function* () {
      const { search } = yield* setup
      for (const value of [
        "yesterday",
        "2026-02-30",
        "1764000000000",
        "2026-11-01T25:00:00Z",
        "2026-11-01T12:00:00+25:00",
      ]) {
        const badSince = yield* search.search({ since: value }).pipe(Effect.flip)
        expect(badSince._tag).toBe("SessionSearch.InvalidDateError")
        const badUntil = yield* search.search({ query: "alpha", until: value }).pipe(Effect.flip)
        expect(badUntil._tag).toBe("SessionSearch.InvalidDateError")
      }
      const message = (yield* search.search({ since: "yesterday" }).pipe(Effect.flip)).message
      expect(message).toBe(
        'Invalid since date "yesterday". Use UTC ISO 8601 (e.g. 2026-11-01 or 2026-11-01T12:00:00Z).',
      )

      const inverted = yield* search.search({ since: "2026-11-02", until: "2026-11-01" }).pipe(Effect.flip)
      expect(inverted._tag).toBe("SessionSearch.InvalidDateError")
      const invertedSearch = yield* search
        .search({ query: "alpha", since: "2026-11-01T12:00:01Z", until: "2026-11-01T12:00:00Z" })
        .pipe(Effect.flip)
      expect(invertedSearch._tag).toBe("SessionSearch.InvalidDateError")
    }),
  )

  it.effect("sets partial only while the current index version is building or failed", () =>
    Effect.gen(function* () {
      const { db, search, addSession, addMessages } = yield* setup
      yield* addSession({ id: "a", title: "Otter notes" })
      yield* addMessages("a", [user("m1", "otter body")])
      yield* SessionSearchIndex.ensure(db)

      const empty = yield* search.search({ query: "otter" })
      expect(empty).toEqual({ partial: true, items: [] })
      expect(Object.keys(empty)).toEqual(["partial", "items"])
      expect(yield* search.search({ query: "--" })).toEqual({ items: [] })

      expect(yield* SessionSearchIndex.buildChunk(db, { limit: 1 })).toEqual({ done: false })
      const building = yield* search.search({ query: "otter" })
      expect(building.partial).toBe(true)
      expect(Object.keys(building)).toEqual(["partial", "items"])
      expect(building.items.map((r) => r.sessionID)).toEqual([ses("a")])

      const listed = yield* search.search()
      expect(listed.partial).toBeUndefined()
      expect("partial" in listed).toBe(false)

      yield* SessionSearchIndex.fail(db, "disk full")
      expect((yield* search.search({ query: "otter" })).partial).toBe(true)
      expect(yield* search.search({ query: "missing" })).toEqual({ partial: true, items: [] })

      yield* SessionSearchIndex.retry(db)
      while (!(yield* SessionSearchIndex.buildChunk(db)).done) {}
      const done = yield* search.search({ query: "otter" })
      expect(done.partial).toBeUndefined()
      expect("partial" in done).toBe(false)
      expect(yield* search.search({ query: "missing" })).toEqual({ items: [] })

      yield* db
        .update(KVTable)
        .set({ value: { version: SessionSearchIndex.Version + 1, status: "building" } })
        .where(eq(KVTable.key, "session.search"))
        .run()
        .pipe(Effect.orDie)
      const newer = yield* search.search({ query: "otter" })
      expect(newer.partial).toBeUndefined()
      expect("partial" in newer).toBe(false)
    }),
  )

  it.effect(
    "reads windows around messageID, from start/end, across compactions, with cursors and tool detail toggle",
    () =>
      Effect.gen(function* () {
        const { search, addSession, addMessages, addParts } = yield* setup
        yield* addSession({ id: "a", title: "Deep session" })
        const compaction = SessionMessage.CompactionCompleted.make({
          id: msg("03"),
          type: "compaction",
          status: "completed",
          reason: "auto",
          summary: "Earlier summary before compaction",
          time: { created: DateTime.makeUnsafe(NOW - 4_000) },
        })
        const sys = SessionMessage.System.make({
          id: msg("04"),
          type: "system",
          text: "Internal system update",
          time: { created: DateTime.makeUnsafe(NOW - 3_000) },
        })
        const idle = SessionMessage.Idle.make({
          id: msg("05"),
          type: "idle",
          outcome: "succeeded",
          time: { created: DateTime.makeUnsafe(NOW - 2_000) },
        })
        yield* addMessages("a", [
          user("01", "before compaction prompt", NOW - 6_000),
          assistant("02", [textPart("before compaction answer")], NOW - 5_000),
          compaction,
          sys,
          idle,
          user("06", "after compaction prompt", NOW - 1_000),
          assistant("07", [], NOW),
        ])
        yield* addParts("a", "07", [
          toolPart("call_1", "read", { path: "src/foo.ts" }, "file body here"),
          toolPart("call_2", "shell", { command: "false" }, "exit code 1", true),
          textPart("answer from part row"),
        ])

        // Reading forward from the start includes pre-compaction messages and skips idle + system by default.
        const startPage = yield* search.read({ sessionID: ses("a"), direction: "after", limit: 2 })
        expect(startPage.session.title).toBe("Deep session")
        expect(startPage.messages.map((m) => m.messageID)).toEqual([msg("01"), msg("02")])
        expect(startPage.older).toBeUndefined()
        expect(startPage.newer).toBe(msg("02"))
        expect(Object.keys(startPage)).toEqual(["session", "newer", "messages"])

        // Passing a cursor back in the same direction never repeats a message.
        const nextPage = yield* search.read({ sessionID: ses("a"), messageID: msg("02"), direction: "after", limit: 2 })
        expect(nextPage.messages.map((m) => m.messageID)).toEqual([msg("03"), msg("06")])
        expect(nextPage.newer).toBe(msg("06"))

        // Around the compaction message, split evenly.
        const middle = yield* search.read({ sessionID: ses("a"), messageID: msg("03"), limit: 3 })
        expect(middle.messages.map((m) => m.messageID)).toEqual([msg("02"), msg("03"), msg("06")])
        expect(middle.older).toBe(msg("02"))
        expect(middle.newer).toBe(msg("06"))
        const earlier = yield* search.read({ sessionID: ses("a"), messageID: msg("02"), direction: "before" })
        expect(earlier.messages.map((m) => m.messageID)).toEqual([msg("01")])
        expect(earlier.older).toBeUndefined()

        // Default read (newest) shows compact one-line tool summaries and part text.
        const latest = yield* search.read({ sessionID: ses("a"), limit: 1 })
        expect(latest.messages).toHaveLength(1)
        expect(latest.messages[0]).toMatchObject({
          messageID: msg("07"),
          type: "assistant",
          text: "answer from part row",
          calls: ['read({"path":"src/foo.ts"})', 'shell({"command":"false"}) → error'],
        })
        expect(latest.older).toBe(msg("07"))
        expect(latest.newer).toBeUndefined()

        // Text comes back whole, and a limit over 50 is clamped instead of rejected.
        expect((yield* search.read({ sessionID: ses("a"), limit: 500 })).messages).toHaveLength(5)

        // full: true expands each tool call's input, output and error, and includes system messages.
        const detailed = yield* search.read({ sessionID: ses("a"), messageID: msg("07"), limit: 5, full: true })
        expect(detailed.messages.map((m) => m.messageID)).toEqual([msg("04"), msg("06"), msg("07")])
        expect(detailed.messages[2]?.calls).toEqual([
          { name: "read", status: "completed", input: '{"path":"src/foo.ts"}', output: "file body here" },
          { name: "shell", status: "error", input: '{"command":"false"}', error: "exit code 1" },
        ])

        // Missing session or message produces typed errors.
        const missingSession = yield* search.read({ sessionID: ses("missing") }).pipe(Effect.flip)
        expect(missingSession._tag).toBe("SessionSearch.SessionNotFoundError")
        const missingMessage = yield* search.read({ sessionID: ses("a"), messageID: msg("missing") }).pipe(Effect.flip)
        expect(missingMessage._tag).toBe("SessionSearch.MessageNotFoundError")
      }),
  )

  it.effect(
    "preserves snippet offsets across backticks, carets, ligatures, and emoji, and handles title-only hits",
    () =>
      Effect.gen(function* () {
        const { search, addSession, addMessages, buildIndex } = yield* setup
        const prefix = "log `code` ^2 😀 ß æ œ ".repeat(25)
        yield* addSession({ id: "title-only", title: "Zeppelin roadmap" })
        yield* addSession({ id: "mixed", title: "Mixed notes" })
        yield* addMessages("mixed", [user("m1", `${prefix}targetneedle after unicode prefix`)])
        yield* buildIndex

        const titleHit = yield* search.search({ query: "zeppelin" })
        expect(titleHit.items[0]?.matches).toHaveLength(1)
        expect(titleHit.items[0]?.matches?.[0]).toMatchObject({ type: "title", snippet: "Zeppelin roadmap" })

        const mixedHit = yield* search.search({ query: "targetneedle" })
        expect(mixedHit.items[0]?.matches?.[0]?.snippet).toContain("targetneedle after unicode prefix")

        expect(SessionSearchIndex.foldText("plain ASCII 123")).toBe("plain ASCII 123")
        expect(SessionSearchIndex.foldText("Łódź Straße æon œil þorn đĐ")).toBe("Lódź Strasse aeon oeil thorn dD")
      }),
  )

  it.effect("skips corrupt message rows when batch window decode falls back to per-row decoding", () =>
    Effect.gen(function* () {
      const { db, search, addSession, addMessages } = yield* setup
      yield* addSession({ id: "a", title: "Partial corrupt" })
      yield* addMessages("a", [user("01", "first valid"), user("02", "will corrupt"), user("03", "last valid")])
      yield* db
        .update(SessionMessageTable)
        .set({ data: { broken: true } as unknown as (typeof SessionMessageTable.$inferInsert)["data"] })
        .where(eq(SessionMessageTable.id, msg("02")))
        .run()
        .pipe(Effect.orDie)

      const page = yield* search.read({ sessionID: ses("a"), direction: "after", limit: 5 })
      expect(page.messages.map((m) => m.messageID)).toEqual([msg("01"), msg("03")])
    }),
  )
})

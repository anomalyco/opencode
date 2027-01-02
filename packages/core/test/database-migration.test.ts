import { describe, expect, test } from "bun:test"
import { $ } from "bun"
import { fileURLToPath } from "url"
import path from "path"
import { SqliteClient } from "@effect/sql-sqlite-bun"
import { EffectDrizzleSqlite } from "@opencode/core/database/drizzle"
import { Cause, Deferred, Effect, Exit, Fiber, Layer } from "effect"
import { Reactivity } from "effect/reactivity"
import { SqlClient, Statement } from "effect/sql"
import { sql } from "drizzle-orm"
import { DatabaseMigration } from "@opencode/core/database/migration"
import { migrations } from "@opencode/core/database/migration.gen"
import workspaceNameMigration from "@opencode/core/database/migration/20260410174513_workspace-name"
import { Database } from "@opencode/core/database/database"
import { SessionSearchIndex } from "@opencode/core/session/search-index"
import { tmpdir } from "./fixture/tmpdir"
import legacyCredentialsMigration from "@opencode/core/database/migration/20260805200742_import_legacy_credentials"
import worktreeMigration from "@opencode/core/database/migration/20260812213948_worktree"
import previousV2Migration from "@opencode/core/database/migration/20260804233008_loose_psylocke"
import workspaceMigration from "@opencode/core/database/migration/20260808023530_workspace_domain"
import executionClaimsMigration from "@opencode/core/database/migration/20260811161259_execution_claim_attempts"
import sessionInboxMigration from "@opencode/core/database/migration/20260812181746_session_inbox"
import sessionViewedStateMigration from "@opencode/core/database/migration/20260819222447_session_viewed_state"
import azureCliCredentialMigration from "@opencode/core/database/migration/20261007190000_azure_cli_external_credential"
import blobMigration from "@opencode/core/database/migration/20261025123711_blob"
import dropSessionPendingMigration from "@opencode/core/database/migration/20261025154125_drop_session_pending"
import scheduleMigration from "@opencode/core/database/migration/20261026223005_schedule"
import scheduleChecksMigration from "@opencode/core/database/migration/20261029165540_schedule_checks"
import automationMigration from "@opencode/core/database/migration/20261116043204_automation"
import automationEventPosition from "@opencode/core/database/migration/20261116181958_automation_event_position"
import automationActiveIndex from "@opencode/core/database/migration/20261116213417_automation_active_index"
import artifactMigration from "@opencode/core/database/migration/20261125001949_artifact"
import artifactProviderMigration from "@opencode/core/database/migration/20261125002931_artifact-provider"
import inboxWakeOnRestartMigration from "@opencode/core/database/migration/20261201211559_inbox_wake_on_restart"
import sessionDoorbellMigration from "@opencode/core/database/migration/20261218030000_session_doorbell"
import automationTimeout from "@opencode/core/database/migration/20261210063519_automation_timeout"
import sessionAssetMigration from "@opencode/core/database/migration/20261211112203_session_asset"
import clearEnvSecretMigration from "@opencode/core/database/migration/20261220221803_clear_env_secret"
import { Global } from "@opencode/util/global"

const run = <A, E>(
  effect: Effect.Effect<A, E, SqlClient.SqlClient | Global.Service>,
  global = Global.make({ data: path.join(process.cwd(), ".test-data") }),
) =>
  Effect.runPromise(
    effect.pipe(
      Effect.provideService(Global.Service, global),
      Effect.provide(SqliteClient.layer({ filename: ":memory:", disableWAL: true })),
      Effect.scoped,
    ),
  )

const makeDb = EffectDrizzleSqlite.makeWithDefaults()

// A real in-memory SqlClient whose schema inspection signals `arrived` and then
// waits on `gate`. Bootstrap inspects the schema as its first locked statement,
// so a database built over this client parks while holding its migration lock.
const parkedClient = (arrived: Deferred.Deferred<void>, gate: Deferred.Deferred<void>) =>
  Layer.effect(
    SqlClient.SqlClient,
    Effect.gen(function* () {
      const client = yield* SqlClient.SqlClient
      const connection = yield* client.reserve
      const park = <A, E>(query: string, effect: Effect.Effect<A, E>) =>
        query.includes("sqlite_master")
          ? Deferred.succeed(arrived, undefined).pipe(Effect.andThen(Deferred.await(gate)), Effect.andThen(effect))
          : effect
      return yield* SqlClient.make({
        acquirer: Effect.succeed({
          ...connection,
          execute: (query, params, transform) => park(query, connection.execute(query, params, transform)),
          executeRaw: (query, params) => park(query, connection.executeRaw(query, params)),
        }),
        compiler: Statement.makeCompilerSqlite(),
        driver: client.driver,
        spanAttributes: [],
      })
    }),
  ).pipe(Layer.provide(SqliteClient.layer({ filename: ":memory:", disableWAL: true })), Layer.provide(Reactivity.layer))

describe("DatabaseMigration", () => {
  test("never runs raw PRAGMA foreign_keys inside migrations", () => {
    const rawPragma = /pragma\s+(?:\w+\.)?foreign_keys\b/i
    for (const migration of migrations) {
      const sources = "statements" in migration ? migration.statements : [migration.up.toString()]
      for (const source of sources) {
        expect(rawPragma.test(source), migration.id + " contains raw PRAGMA foreign_keys").toBe(false)
      }
    }
  })

  test("keeps or cleanly drops all session_search views and triggers across migrations", async () => {
    // SessionSearchIndex landed in b8fe9ac67f (2026-11-20); earlier migrations never ran with it attached.
    const before = migrations.filter((migration) => migration.id < "20261120")
    const after = migrations.filter((migration) => migration.id >= "20261120")
    expect(before.length).toBeGreaterThan(0)
    expect(after.length).toBeGreaterThan(0)

    const hint =
      "Drop all session_search* triggers and views (including session_search_source) at the start of the migration; SessionSearchIndex.ensure will recreate and rebuild them on next startup."

    for (const legacy of ["OFF", "ON"] as const) {
      await using tmp = await tmpdir()
      await run(
        Effect.gen(function* () {
          const db = yield* makeDb
          const snapshot = () =>
            db.all<{ type: string; name: string; sql: string }>(
              sql`SELECT type, name, sql FROM sqlite_master WHERE name GLOB 'session_search*' AND type IN ('view', 'trigger') ORDER BY type, name`,
            )

          yield* DatabaseMigration.applyOnly(db, before)
          expect((yield* SessionSearchIndex.ensure(db)).status).toBe("ready")
          yield* db.run(sql.raw(`PRAGMA legacy_alter_table = ${legacy}`))

          for (const migration of after) {
            const prev = yield* snapshot()
            expect(prev.length).toBeGreaterThan(0)
            const exit = yield* Effect.exit(DatabaseMigration.applyOnly(db, [migration]))
            if (Exit.isFailure(exit)) {
              throw new Error(
                `Migration ${migration.id} failed with session_search* attached (legacy_alter_table = ${legacy}). ${hint}\n${Cause.pretty(exit.cause)}`,
              )
            }
            const next = yield* snapshot()
            if (next.length === 0) {
              expect((yield* SessionSearchIndex.ensure(db)).status).toBe("ready")
              continue
            }
            expect(
              next,
              `Migration ${migration.id} partially dropped or altered session_search* views/triggers (legacy_alter_table = ${legacy}). ${hint}`,
            ).toEqual(prev)
          }
        }),
        Global.make({ data: tmp.path }),
      )
    }
  })

  test("defaults missing workspace names while preserving legacy workspace data", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`
          CREATE TABLE workspace (
            id text PRIMARY KEY,
            type text NOT NULL,
            branch text,
            directory text,
            extra text,
            project_id text NOT NULL
          )
        `)
        yield* db.run(sql`
          INSERT INTO workspace (id, type, branch, directory, extra, project_id)
          VALUES ('wrk_legacy', 'remote', 'main', '/repo', '{}', 'proj_legacy')
        `)

        yield* DatabaseMigration.applyOnly(db, [workspaceNameMigration])

        expect(yield* db.get(sql`SELECT id, name, branch, directory, extra FROM workspace`)).toEqual({
          id: "wrk_legacy",
          name: "",
          branch: "main",
          directory: "/repo",
          extra: "{}",
        })
      }),
    )
  })

  test("imports unnamed legacy Drizzle journal entries by their actual migration timestamps", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`CREATE TABLE __drizzle_migrations (id integer PRIMARY KEY, hash text, created_at integer)`)
        yield* db.run(sql`
          INSERT INTO __drizzle_migrations (hash, created_at)
          VALUES ('', ${Date.UTC(2026, 3, 10, 17, 45, 13)})
        `)

        yield* DatabaseMigration.applyOnly(db, [workspaceNameMigration])

        expect(yield* db.all(sql`SELECT id FROM migration`)).toEqual([{ id: "20260410174513_workspace-name" }])
      }),
    )
  })

  test("rejects unknown legacy Drizzle journal timestamps instead of guessing completed migrations", async () => {
    await expect(
      run(
        Effect.gen(function* () {
          const db = yield* makeDb
          yield* db.run(sql`CREATE TABLE __drizzle_migrations (id integer PRIMARY KEY, hash text, created_at integer)`)
          yield* db.run(sql`INSERT INTO __drizzle_migrations (hash, created_at) VALUES ('', 1234567890000)`)
          yield* DatabaseMigration.applyOnly(db, [workspaceNameMigration])
        }),
      ),
    ).rejects.toThrow("does not match any known migration")
  })

  test("serializes concurrent embedded initialization for one database path", async () => {
    await using tmp = await tmpdir()
    const filename = path.join(tmp.path, "embedded.sqlite")

    await Effect.runPromise(
      Effect.all(
        [Database.layer({ path: filename }), Database.layer({ path: filename })].map((layer) =>
          Effect.scoped(Layer.build(layer)),
        ),
        { concurrency: "unbounded" },
      ).pipe(Effect.provideService(Global.Service, Global.make({ data: tmp.path }))),
    )
  })

  test("bootstraps distinct databases without waiting on each other's lock", async () => {
    await Effect.runPromise(
      Effect.gen(function* () {
        const arrived = yield* Deferred.make<void>()
        const gate = yield* Deferred.make<void>()
        // Park the first database inside its bootstrap, after it holds its lock.
        const parked = yield* Effect.forkScoped(
          Layer.build(Database.layerFromClient.pipe(Layer.provide(parkedClient(arrived, gate)))),
        )
        yield* Deferred.await(arrived)

        yield* Layer.build(
          Database.layerFromClient.pipe(Layer.provide(SqliteClient.layer({ filename: ":memory:", disableWAL: true }))),
        ).pipe(Effect.timeout("2 seconds"))

        expect(parked.pollUnsafe()).toBeUndefined()
        yield* Deferred.succeed(gate, undefined)
        yield* Fiber.join(parked)
      }).pipe(
        Effect.provideService(Global.Service, Global.make({ data: path.join(process.cwd(), ".test-data") })),
        Effect.scoped,
      ),
    )
  })

  if (process.platform === "linux") {
    test("declared schema has no ungenerated migrations", async () => {
      const result = await $`bun ${fileURLToPath(new URL("../script/migration.ts", import.meta.url))} --check`
        .quiet()
        .nothrow()
      expect(result.exitCode, result.stderr.toString()).toBe(0)
      expect(result.stdout.toString()).toContain("No schema changes, nothing to migrate")
    }, 30_000)
  }

  test("bootstraps the current schema and records the migration registry", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* DatabaseMigration.apply(db)

        expect(yield* db.get(sql`SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'session_v2'`)).toEqual(
          {
            name: "session_v2",
          },
        )
        expect(
          yield* db.get(sql`SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'session_pending'`),
        ).toBeUndefined()
        expect(yield* db.get(sql`SELECT count(*) AS count FROM migration`)).toEqual({ count: migrations.length })
      }),
    )
  })

  test("adds nullable attention state to existing sessions", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`CREATE TABLE session_v2 (id text PRIMARY KEY, title text)`)
        yield* db.run(sql`INSERT INTO session_v2 (id, title) VALUES ('ses_existing', 'Existing')`)

        yield* DatabaseMigration.applyOnly(db, [sessionViewedStateMigration])
        yield* DatabaseMigration.applyOnly(db, [sessionViewedStateMigration])

        expect(yield* db.get(sql`SELECT id, title, time_idle, time_viewed, idle_outcome FROM session_v2`)).toEqual({
          id: "ses_existing",
          title: "Existing",
          time_idle: null,
          time_viewed: null,
          idle_outcome: null,
        })
        expect(yield* db.get(sql`SELECT count(*) AS count FROM migration`)).toEqual({ count: 1 })
      }),
    )
  })

  test("drops the unused session_pending table and its indexes", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`CREATE TABLE session_pending (id text PRIMARY KEY, session_id text NOT NULL)`)
        yield* db.run(sql`CREATE INDEX session_pending_session_delivery_seq_idx ON session_pending (session_id)`)
        yield* db.run(sql`INSERT INTO session_pending VALUES ('pending', 'session')`)

        yield* DatabaseMigration.applyOnly(db, [dropSessionPendingMigration])

        expect(yield* db.all(sql`SELECT name FROM sqlite_master WHERE name LIKE 'session_pending%'`)).toEqual([])
      }),
    )
  })

  test("backfills wake_on_restart marks into doorbells, clears the marks, and retains the column", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`CREATE TABLE session_v2 (id text PRIMARY KEY, revert text)`)
        yield* db.run(
          sql`CREATE TABLE session_inbox (id text PRIMARY KEY, session_id text NOT NULL, delivery text NOT NULL)`,
        )
        yield* DatabaseMigration.applyOnly(db, [inboxWakeOnRestartMigration])
        yield* db.run(sql`
          INSERT INTO session_v2 (id, revert) VALUES
            ('ses_marked', NULL),
            ('ses_queued', NULL),
            ('ses_reverted', '{}')
        `)
        yield* db.run(sql`
          INSERT INTO session_inbox (id, session_id, delivery, wake_on_restart) VALUES
            ('msg_marked', 'ses_marked', 'steer', 1),
            ('msg_queued', 'ses_queued', 'queue', 1),
            ('msg_reverted', 'ses_reverted', 'steer', 1)
        `)
        yield* DatabaseMigration.applyOnly(db, [sessionDoorbellMigration])
        expect(yield* db.all(sql`SELECT id, doorbell FROM session_v2 ORDER BY id`)).toEqual([
          { id: "ses_marked", doorbell: 1 },
          { id: "ses_queued", doorbell: 1 },
          { id: "ses_reverted", doorbell: 1 },
        ])
        expect(
          (yield* db.all<{ name: string }>(sql`SELECT name FROM pragma_table_info('session_inbox')`)).map(
            (column) => column.name,
          ),
        ).toEqual(["id", "session_id", "delivery", "wake_on_restart"])
        expect(yield* db.all(sql`SELECT id, wake_on_restart FROM session_inbox ORDER BY id`)).toEqual([
          { id: "msg_marked", wake_on_restart: 0 },
          { id: "msg_queued", wake_on_restart: 0 },
          { id: "msg_reverted", wake_on_restart: 0 },
        ])
      }),
    )
  })

  test("rejects a non-empty database without a session table", async () => {
    await expect(
      run(
        Effect.gen(function* () {
          const db = yield* makeDb
          yield* db.run(sql`CREATE TABLE unrelated (id text PRIMARY KEY)`)
          yield* DatabaseMigration.apply(db)
        }),
      ),
    ).rejects.toThrow("Database is not empty and has no session table")
  })

  test("bootstraps alongside underscore-prefixed embedder tables", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`CREATE TABLE _embedder_state (id text PRIMARY KEY)`)
        yield* DatabaseMigration.apply(db)
        expect(yield* db.get(sql`SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'session_v2'`)).toEqual(
          { name: "session_v2" },
        )
      }),
    )
  })

  test("applies generic migrations once and records their order", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`CREATE TABLE session (id text PRIMARY KEY)`)
        const input = [
          {
            id: "first",
            up: (tx: Parameters<Parameters<typeof db.transaction>[0]>[0]) =>
              tx.run(sql`CREATE TABLE applied (id text PRIMARY KEY)`),
          },
          {
            id: "second",
            up: (tx: Parameters<Parameters<typeof db.transaction>[0]>[0]) =>
              tx.run(sql`INSERT INTO applied (id) VALUES ('second')`),
          },
        ]

        yield* DatabaseMigration.applyOnly(db, input)
        yield* DatabaseMigration.applyOnly(db, input)

        expect(yield* db.all(sql`SELECT id FROM applied`)).toEqual([{ id: "second" }])
        expect(yield* db.all(sql`SELECT id FROM migration ORDER BY time_completed, id`)).toEqual([
          { id: "first" },
          { id: "second" },
        ])
      }),
    )
  })

  test("preserves previous V2 state through the current migration lineage", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`PRAGMA foreign_keys = ON`)
        yield* db.run(sql`CREATE TABLE migration (id text PRIMARY KEY, time_completed integer NOT NULL)`)
        yield* db.run(sql`
          INSERT INTO migration (id, time_completed)
          VALUES ('20260730195856_optional_session_title', 1)
        `)
        yield* db.run(sql`CREATE TABLE project (id text PRIMARY KEY)`)
        yield* db.run(sql`
          CREATE TABLE project_directory (
            project_id text NOT NULL,
            directory text NOT NULL,
            type text,
            strategy text,
            time_created integer NOT NULL,
            PRIMARY KEY (project_id, directory)
          )
        `)
        yield* db.run(sql`
          CREATE TABLE workspace (
            id text PRIMARY KEY,
            type text NOT NULL,
            name text NOT NULL,
            project_id text NOT NULL,
            time_used integer NOT NULL
          )
        `)
        yield* db.run(sql`
          CREATE TABLE session (
            id text PRIMARY KEY,
            project_id text NOT NULL REFERENCES project(id) ON DELETE CASCADE,
            workspace_id text,
            parent_id text,
            time_suspended integer
          )
        `)
        yield* db.run(sql`CREATE INDEX session_project_idx ON session (project_id)`)
        yield* db.run(sql`CREATE INDEX session_workspace_idx ON session (workspace_id)`)
        yield* db.run(sql`CREATE INDEX session_parent_idx ON session (parent_id)`)
        yield* db.run(
          sql`CREATE INDEX session_time_suspended_idx ON session (time_suspended) WHERE "session"."time_suspended" IS NOT NULL`,
        )
        yield* db.run(sql`
          CREATE TABLE session_message (
            id text PRIMARY KEY,
            session_id text NOT NULL REFERENCES session(id) ON DELETE CASCADE,
            data text NOT NULL
          )
        `)
        yield* db.run(sql`CREATE TABLE message (id text PRIMARY KEY, session_id text NOT NULL)`)
        yield* db.run(sql`
          CREATE TABLE session_pending (
            id text PRIMARY KEY,
            session_id text NOT NULL REFERENCES session(id) ON DELETE CASCADE
          )
        `)
        yield* db.run(sql`CREATE TABLE event_sequence (aggregate_id text PRIMARY KEY, seq integer NOT NULL)`)
        yield* db.run(sql`
          CREATE TABLE event (
            id text PRIMARY KEY,
            aggregate_id text NOT NULL REFERENCES event_sequence(aggregate_id) ON DELETE CASCADE,
            seq integer NOT NULL,
            created integer NOT NULL,
            type text NOT NULL,
            data text NOT NULL
          )
        `)
        yield* db.run(sql`CREATE TABLE data_migration (name text PRIMARY KEY)`)
        yield* db.run(sql`INSERT INTO project VALUES ('project')`)
        yield* db.run(sql`INSERT INTO project_directory VALUES ('project', '/repo', 'main', NULL, 1)`)
        yield* db.run(sql`INSERT INTO session VALUES ('session', 'project', NULL, NULL, NULL)`)
        yield* db.run(sql`INSERT INTO session_message VALUES ('message', 'session', '{"text":"preserved"}')`)
        yield* db.run(sql`INSERT INTO session_pending VALUES ('pending', 'session')`)
        yield* db.run(sql`INSERT INTO event_sequence VALUES ('session', 41)`)
        yield* db.run(sql`INSERT INTO event VALUES ('event', 'session', 41, 1, 'session.text.ended.1', '{}')`)

        yield* DatabaseMigration.applyOnly(db, [
          previousV2Migration,
          workspaceMigration,
          executionClaimsMigration,
          sessionInboxMigration,
          worktreeMigration,
        ])

        expect(yield* db.get(sql`SELECT id, resume_attempts FROM session_v2`)).toEqual({
          id: "session",
          resume_attempts: 0,
        })
        expect(yield* db.get(sql`SELECT id, data FROM session_message`)).toEqual({
          id: "message",
          data: '{"text":"preserved"}',
        })
        expect(yield* db.get(sql`SELECT id FROM session_pending`)).toEqual({ id: "pending" })
        expect(yield* db.get(sql`SELECT seq FROM event_sequence`)).toEqual({ seq: 41 })
        expect(yield* db.get(sql`SELECT id, seq FROM event`)).toEqual({ id: "event", seq: 41 })
        expect(
          yield* db.get(sql`SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'session'`),
        ).toBeUndefined()
        expect(yield* db.get(sql`SELECT directory FROM worktree`)).toEqual({ directory: "/repo" })
        expect(yield* db.all<{ table: string }>(sql`PRAGMA foreign_key_list(session_message)`)).toContainEqual(
          expect.objectContaining({ table: "session_v2" }),
        )
        expect(yield* db.all<{ table: string }>(sql`PRAGMA foreign_key_list(session_pending)`)).toContainEqual(
          expect.objectContaining({ table: "session_v2" }),
        )
      }),
    )
  })

  test("rejects previous V2 databases with V1-only session history", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`CREATE TABLE migration (id text PRIMARY KEY, time_completed integer NOT NULL)`)
        yield* db.run(sql`
          INSERT INTO migration (id, time_completed)
          VALUES ('20260730195856_optional_session_title', 1)
        `)
        yield* db.run(sql`CREATE TABLE session (id text PRIMARY KEY)`)
        yield* db.run(sql`CREATE TABLE session_message (id text PRIMARY KEY, session_id text NOT NULL)`)
        yield* db.run(sql`CREATE TABLE message (id text PRIMARY KEY, session_id text NOT NULL)`)
        yield* db.run(sql`INSERT INTO session VALUES ('session')`)
        yield* db.run(sql`INSERT INTO message VALUES ('message', 'session')`)

        expect((yield* Effect.exit(DatabaseMigration.applyOnly(db, [previousV2Migration])))._tag).toBe("Failure")
        expect(yield* db.get(sql`SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'session'`)).toEqual({
          name: "session",
        })
        expect(yield* db.get(sql`SELECT id FROM migration WHERE id = ${previousV2Migration.id}`)).toBeUndefined()
      }),
    )
  })

  test("copies project directories into worktrees without removing the old table", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`CREATE TABLE project (id text PRIMARY KEY)`)
        yield* db.run(
          sql`CREATE TABLE project_directory (project_id text NOT NULL, directory text NOT NULL, type text, strategy text, time_created integer NOT NULL, PRIMARY KEY (project_id, directory))`,
        )
        yield* db.run(
          sql`INSERT INTO project_directory (project_id, directory, type, strategy, time_created) VALUES ('project', '/root', 'main', NULL, 1), ('project', '/legacy', 'git_worktree', NULL, 2), ('project', '/strategy', NULL, 'git_worktree', 3), ('project', '/custom', NULL, 'acme/snapshot', 4)`,
        )

        yield* DatabaseMigration.applyOnly(db, [worktreeMigration])

        expect(yield* db.all(sql`SELECT directory, strategy FROM worktree ORDER BY directory`)).toEqual([
          { directory: "/custom", strategy: "acme/snapshot" },
          { directory: "/legacy", strategy: "git" },
          { directory: "/root", strategy: null },
          { directory: "/strategy", strategy: "git" },
        ])
        expect(yield* db.get(sql`SELECT count(*) AS count FROM project_directory`)).toEqual({ count: 4 })
      }),
    )
  })

  test("moves plain live schedules to automations and drops the schedule table", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(
          sql`CREATE TABLE session_v2 (id text PRIMARY KEY, project_id text NOT NULL, directory text NOT NULL)`,
        )
        yield* db.run(sql`INSERT INTO session_v2 VALUES ('ses_1', 'prj_1', '/repo')`)
        yield* DatabaseMigration.applyOnly(db, [scheduleMigration, scheduleChecksMigration])
        const insert = (
          id: string,
          when: string,
          extra: { status?: string; check?: string; remaining?: number; name?: string } = {},
        ) =>
          db.run(sql`
            INSERT INTO schedule (id, session_id, name, action, "when", tz, status, next_due_at, remaining_runs, "check", run_count, last_message_id, time_created, time_updated)
            VALUES (${id}, 'ses_1', ${extra.name ?? null}, '{"type":"prompt","prompt":"check the build"}', ${when}, 'UTC', ${extra.status ?? "active"}, 60000, ${extra.remaining ?? null}, ${extra.check ?? null}, 2, ${`msg_${id}_2`}, 1, 2)
          `)
        yield* insert("sch_cron", '{"type":"cron","cron":"0 9 * * *"}', { name: "morning" })
        yield* insert("sch_in", '{"type":"in","in":"1 minute"}', { status: "paused" })
        yield* insert("sch_gated", '{"type":"every","every":"1 minute"}', {
          check: '{"mode":"if","condition":{"type":"shell","run":"true"}}',
        })
        yield* insert("sch_counted", '{"type":"every","every":"1 minute"}', { remaining: 2 })
        yield* insert("sch_done", '{"type":"every","every":"1 minute"}', { status: "done" })

        yield* DatabaseMigration.applyOnly(db, [automationMigration, automationEventPosition, automationActiveIndex])

        expect(
          yield* db.all(
            sql`SELECT id, project_id, session_id, directory, name, "trigger", action, status, next_due_at, run_count, last_message_id, event_position FROM automation ORDER BY id`,
          ),
        ).toEqual([
          {
            id: "aut_cron",
            project_id: "prj_1",
            session_id: "ses_1",
            directory: "/repo",
            name: "morning",
            trigger: '{"type":"cron","cron":"0 9 * * *"}',
            action: '{"type":"prompt","prompt":"check the build","to":{"session":"ses_1"}}',
            status: "active",
            next_due_at: 60000,
            run_count: 2,
            last_message_id: "msg_sch_cron_2",
            event_position: null,
          },
          {
            id: "aut_in",
            project_id: "prj_1",
            session_id: "ses_1",
            directory: "/repo",
            name: "check the build",
            trigger: '{"type":"at","at":"1970-01-01T00:01:00.000Z"}',
            action: '{"type":"prompt","prompt":"check the build","to":{"session":"ses_1"}}',
            status: "paused",
            next_due_at: 60000,
            run_count: 2,
            last_message_id: "msg_sch_in_2",
            event_position: null,
          },
        ])
        expect(yield* db.all(sql`SELECT name FROM sqlite_master WHERE name LIKE 'schedule%'`)).toEqual([])
      }),
    )
  })

  test("moves artifact KV records to the artifact table and leaves every other key", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(
          sql`CREATE TABLE kv (key text PRIMARY KEY, value text NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL)`,
        )
        const record = (id: string, provider: string, sessionID?: string) =>
          JSON.stringify({
            info: {
              id,
              provider,
              ...(sessionID ? { sessionID } : {}),
              title: `${provider} page`,
              entry: "index.html",
              url: `https://${provider}.example.test/${id}/`,
              time: { created: 100, updated: 200 },
            },
            directory: "/repo",
            projectID: "prj_1",
          })
        const keys = {
          "artifact:item:art_console": record("art_console", "console", "ses_1"),
          "artifact:item:art_local": record("art_local", "local"),
          "artifact:item:art_plugin": record("art_plugin", "cloudflare"),
          // `LIKE 'artifact:item:%'` would take these: `_` matches any character, and `;` sorts right after `:`.
          "artifact:itemXart_lookalike": "{}",
          "artifact:item;": "{}",
          "plugin:0063:artifact-slug:art_console": JSON.stringify("console-page-onsole"),
        }
        yield* Effect.forEach(Object.entries(keys), ([key, value]) =>
          db.run(sql`INSERT INTO kv VALUES (${key}, ${value}, 1, 1)`),
        )

        yield* DatabaseMigration.applyOnly(db, [artifactMigration])

        expect(
          yield* db.all(
            sql`SELECT id, project_id, session_id, directory, provider, title, entry, url, time_created, time_updated FROM artifact ORDER BY id`,
          ),
        ).toEqual(
          (
            [
              ["art_console", "console", "ses_1"],
              ["art_local", "local", null],
              ["art_plugin", "cloudflare", null],
            ] as const
          ).map(([id, provider, sessionID]) => ({
            id,
            project_id: "prj_1",
            session_id: sessionID,
            directory: "/repo",
            provider,
            title: `${provider} page`,
            entry: "index.html",
            url: `https://${provider}.example.test/${id}/`,
            time_created: 100,
            time_updated: 200,
          })),
        )
        expect(yield* db.all(sql`SELECT key FROM kv ORDER BY key`)).toEqual([
          { key: "artifact:item;" },
          { key: "artifact:itemXart_lookalike" },
          { key: "plugin:0063:artifact-slug:art_console" },
        ])

        // Console's and local artifacts get the audience they had; another plugin's stays unknown.
        yield* DatabaseMigration.applyOnly(db, [artifactProviderMigration])
        expect(
          yield* db.all(sql`SELECT id, visibility, destination, manifest, receipt FROM artifact ORDER BY id`),
        ).toEqual(
          (
            [
              ["art_console", "private", null],
              ["art_local", "local", "local"],
              ["art_plugin", null, null],
            ] as const
          ).map(([id, visibility, destination]) => ({
            id,
            visibility,
            destination,
            manifest: '{"spa":false,"bindings":[],"crons":[]}',
            receipt: null,
          })),
        )
      }),
    )
  })

  test("imports legacy JSON credentials without changing the source file or existing credentials", async () => {
    await using tmp = await tmpdir()
    const source = path.join(tmp.path, "auth.json")
    const content = JSON.stringify({
      openai: { type: "oauth", refresh: "refresh", access: "access", expires: 123, accountId: "account" },
      anthropic: { type: "api", key: "legacy-key", metadata: { region: "us" } },
      google: { type: "api", key: "google-key", metadata: { region: "us" } },
      "github-copilot": { type: "oauth", refresh: "refresh", access: "access", expires: 123 },
      "custom-provider": { type: "api", key: "custom-key" },
      "https://example.com/": { type: "wellknown", key: "TOKEN", token: "wellknown-key" },
      invalid: { type: "unknown" },
    })

    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* DatabaseMigration.apply(db)
        yield* Effect.promise(() => Bun.write(source, content))
        const now = Date.now()
        yield* db.run(sql`
          INSERT INTO credential (id, integration_id, label, value, time_created, time_updated)
          VALUES ('existing', 'anthropic', 'Existing', ${JSON.stringify({ type: "key", key: "current-key" })}, ${now}, ${now})
        `)

        yield* db.run(sql`DELETE FROM migration WHERE id = ${legacyCredentialsMigration.id}`)
        yield* DatabaseMigration.applyOnly(db, [legacyCredentialsMigration])
        yield* DatabaseMigration.applyOnly(db, [legacyCredentialsMigration])

        expect(yield* db.all(sql`SELECT integration_id, label, value FROM credential ORDER BY integration_id`)).toEqual(
          [
            {
              integration_id: "anthropic",
              label: "Existing",
              value: JSON.stringify({ type: "key", key: "current-key" }),
            },
            {
              integration_id: "custom-provider",
              label: "API key",
              value: JSON.stringify({ type: "key", key: "custom-key" }),
            },
            {
              integration_id: "github-copilot",
              label: "OAuth",
              value: JSON.stringify({
                type: "oauth",
                methodID: "device",
                refresh: "refresh",
                access: "access",
                expires: 123,
              }),
            },
            {
              integration_id: "google",
              label: "API key",
              value: JSON.stringify({ type: "key", key: "google-key", metadata: { region: "us" } }),
            },
            {
              integration_id: "https://example.com",
              label: "API key",
              value: JSON.stringify({ type: "key", key: "wellknown-key" }),
            },
            {
              integration_id: "openai",
              label: "OAuth",
              value: JSON.stringify({
                type: "oauth",
                methodID: "chatgpt-browser",
                refresh: "refresh",
                access: "access",
                expires: 123,
                metadata: { accountID: "account" },
              }),
            },
          ],
        )
        expect(yield* db.get(sql`SELECT value FROM kv WHERE key = 'wellknown:sources'`)).toEqual({
          value: JSON.stringify(["https://example.com"]),
        })
      }),
      Global.make({ data: tmp.path }),
    )

    expect(await Bun.file(source).text()).toBe(content)
  })

  test("imports legacy credentials when bootstrapping a fresh database", async () => {
    await using tmp = await tmpdir()
    await Bun.write(
      path.join(tmp.path, "auth.json"),
      JSON.stringify({ openai: { type: "oauth", refresh: "refresh", access: "access", expires: 123 } }),
    )

    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* DatabaseMigration.apply(db)

        expect(yield* db.all(sql`SELECT integration_id, label FROM credential`)).toEqual([
          { integration_id: "openai", label: "OAuth" },
        ])
      }),
      Global.make({ data: tmp.path }),
    )
  })

  test("leaves legacy credentials out of in-memory databases", async () => {
    await using tmp = await tmpdir()
    await Bun.write(
      path.join(tmp.path, "auth.json"),
      JSON.stringify({ openai: { type: "oauth", refresh: "refresh", access: "access", expires: 123 } }),
    )

    const rows = await Effect.runPromise(
      Database.Service.use((database) => database.db.all(sql`SELECT id FROM credential`)).pipe(
        Effect.provide(Database.layer({ path: ":memory:" })),
        Effect.provideService(Global.Service, Global.make({ data: tmp.path })),
      ),
    )
    expect(rows).toEqual([])
  })

  test("bootstraps a fresh database when the legacy credential file is malformed", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "auth.json"), "not json")

    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* DatabaseMigration.apply(db)

        expect(yield* db.all(sql`SELECT id FROM credential`)).toEqual([])
      }),
      Global.make({ data: tmp.path }),
    )
  })

  test("skips legacy credential import when the source file is absent", async () => {
    await using tmp = await tmpdir()

    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* DatabaseMigration.apply(db)
        yield* db.run(sql`DELETE FROM migration WHERE id = ${legacyCredentialsMigration.id}`)
        yield* DatabaseMigration.applyOnly(db, [legacyCredentialsMigration])

        expect(yield* db.all(sql`SELECT id FROM credential`)).toEqual([])
      }),
      Global.make({ data: tmp.path }),
    )
  })

  test("moves Azure CLI connections saved as OAuth credentials to external credentials", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* DatabaseMigration.apply(db)
        const now = Date.now()
        const oauth = { type: "oauth", methodID: "azure-cli", access: "token", refresh: "azure-cli", expires: 123 }
        yield* db.run(sql`
          INSERT INTO credential (id, integration_id, label, value, time_created, time_updated) VALUES
            ('cli', 'azure', 'Azure CLI', ${JSON.stringify({ ...oauth, metadata: { resourceName: "my-models" } })}, ${now}, ${now}),
            ('cli-configured', 'azure', 'Azure CLI', ${JSON.stringify(oauth)}, ${now}, ${now}),
            ('key', 'azure', 'API key', ${JSON.stringify({ type: "key", key: "secret" })}, ${now}, ${now}),
            ('other', 'openai', 'OAuth', ${JSON.stringify(oauth)}, ${now}, ${now})
        `)

        yield* db.run(sql`DELETE FROM migration WHERE id = ${azureCliCredentialMigration.id}`)
        yield* DatabaseMigration.applyOnly(db, [azureCliCredentialMigration])

        expect(yield* db.all(sql`SELECT id, value FROM credential ORDER BY id`)).toEqual([
          {
            id: "cli",
            value: JSON.stringify({ type: "external", methodID: "azure-cli", metadata: { resourceName: "my-models" } }),
          },
          { id: "cli-configured", value: JSON.stringify({ type: "external", methodID: "azure-cli" }) },
          { id: "key", value: JSON.stringify({ type: "key", key: "secret" }) },
          { id: "other", value: JSON.stringify(oauth) },
        ])
      }),
    )
  })

  test("empties the retained env_secret table without dropping it", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* DatabaseMigration.apply(db)
        const now = Date.now()
        yield* db.run(sql`
          INSERT INTO env_secret (id, name, scope, scope_key, value, time_created, time_updated)
          VALUES ('one', 'API_KEY', 'global', 'global', 'plain', ${now}, ${now})
        `)
        const rerun = Effect.gen(function* () {
          yield* db.run(sql`DELETE FROM migration WHERE id = ${clearEnvSecretMigration.id}`)
          yield* DatabaseMigration.applyOnly(db, [clearEnvSecretMigration])
          return yield* db.get(sql`SELECT count(*) AS count FROM env_secret`)
        })

        expect(yield* rerun).toEqual({ count: 0 })
        // The table is already empty on a database that never stored a secret.
        expect(yield* rerun).toEqual({ count: 0 })
      }),
    )
  })
  test.each([
    ["20261210185440_session_asset", "present"],
    ["20261211110435_session_asset", "dropped"],
    ["20261211110435_session_asset", "unapplied"],
  ] as const)("upgrades draft %s with automation timeout %s", async (id, timeout) => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`CREATE TABLE automation (id text PRIMARY KEY)`)
        yield* db.run(sql`INSERT INTO automation VALUES ('task')`)
        yield* db.run(sql`CREATE TABLE session_v2 (id text PRIMARY KEY)`)
        yield* db.run(sql`CREATE TABLE blob_v2 (id text PRIMARY KEY)`)
        yield* db.run(sql`INSERT INTO session_v2 VALUES ('session')`)
        yield* db.run(sql`INSERT INTO blob_v2 VALUES ('blob')`)
        yield* DatabaseMigration.applyOnly(db, timeout === "unapplied" ? [] : [automationTimeout])
        if (timeout === "dropped") yield* db.run(sql`ALTER TABLE automation DROP COLUMN timeout`)
        if (timeout === "present") yield* db.run(sql`UPDATE automation SET timeout = '5m'`)
        yield* db.run(
          sql`CREATE TABLE session_asset (
            id text PRIMARY KEY, session_id text REFERENCES session_v2(id) ON DELETE CASCADE,
            blob_id text REFERENCES blob_v2(id) ON DELETE SET NULL, seq integer, position integer
          )`,
        )
        yield* db.run(sql`INSERT INTO session_asset VALUES ('asset', 'session', 'blob', 1, 0)`)
        yield* db.run(sql`CREATE INDEX session_asset_session_seq_idx ON session_asset(session_id, seq, position)`)
        yield* db.run(sql`INSERT INTO migration VALUES (${id}, 1)`)

        yield* DatabaseMigration.applyOnly(db, [automationTimeout, sessionAssetMigration])
        yield* DatabaseMigration.applyOnly(db, [automationTimeout, sessionAssetMigration])
        expect(yield* db.all(sql`SELECT environment_id, text FROM session_asset`)).toEqual([])
        expect(yield* db.all(sql`SELECT * FROM automation`)).toEqual([
          { id: "task", timeout: timeout === "present" ? "5m" : null },
        ])
        expect(yield* db.all(sql`SELECT * FROM session_v2`)).toEqual([{ id: "session" }])
        expect(yield* db.all(sql`SELECT * FROM blob_v2`)).toEqual([{ id: "blob" }])
      }),
    )
  })

  test("rolls back a failed migration without recording it", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`CREATE TABLE session (id text PRIMARY KEY)`)
        const migration = {
          id: "failing",
          up: (tx: Parameters<Parameters<typeof db.transaction>[0]>[0]) =>
            Effect.gen(function* () {
              yield* tx.run(sql`CREATE TABLE rolled_back (id text PRIMARY KEY)`)
              yield* Effect.fail(new Error("stop"))
            }),
        }

        expect((yield* Effect.exit(DatabaseMigration.applyOnly(db, [migration])))._tag).toBe("Failure")
        expect(
          yield* db.get(sql`SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'rolled_back'`),
        ).toBeUndefined()
        expect(yield* db.get(sql`SELECT id FROM migration WHERE id = 'failing'`)).toBeUndefined()
      }),
    )
  })

  test("suspends foreign keys outside migrations that rebuild referenced tables", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`PRAGMA foreign_keys = ON`)
        yield* db.run(sql`CREATE TABLE session (id text PRIMARY KEY, title text NOT NULL)`)
        yield* db.run(
          sql`CREATE TABLE message (id text PRIMARY KEY, session_id text NOT NULL REFERENCES session(id) ON DELETE CASCADE)`,
        )
        yield* db.run(sql`INSERT INTO session VALUES ('session', 'title')`)
        yield* db.run(sql`INSERT INTO message VALUES ('message', 'session')`)

        yield* DatabaseMigration.applyOnly(db, [
          {
            id: "rebuild",
            foreignKeys: false,
            up: (tx) =>
              Effect.gen(function* () {
                yield* tx.run(sql`CREATE TABLE next_session (id text PRIMARY KEY, title text)`)
                yield* tx.run(sql`INSERT INTO next_session SELECT * FROM session`)
                yield* tx.run(sql`DROP TABLE session`)
                yield* tx.run(sql`ALTER TABLE next_session RENAME TO session`)
              }),
          },
        ])

        expect(yield* db.get(sql`SELECT id FROM message`)).toEqual({ id: "message" })
        expect(yield* db.get<{ foreign_keys: number }>(sql`PRAGMA foreign_keys`)).toEqual({ foreign_keys: 1 })
      }),
    )
  })

  test("merges machine, device_client, and device_legacy_token into device", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        const targetIdx = migrations.findIndex((m) => m.id === "20270102042713_device_table")
        expect(targetIdx).toBeGreaterThan(0)
        yield* DatabaseMigration.applyOnly(db, migrations.slice(0, targetIdx))

        // Linked client + worker (machine.key wins over stale device_client.worker_key).
        yield* db.run(sql`INSERT INTO machine (id, key, time_created) VALUES ('mac-studio', 'wkey-linked-fresh', 100)`)
        yield* db.run(sql`
          INSERT INTO device_client (id, name, role, platform, key, token_hash, worker_id, worker_key, time_created, time_last_seen)
          VALUES ('dev_linked', 'Mac Studio', 'desktop', 'darwin/arm64', 'ckey-linked', NULL, 'mac-studio', 'wkey-linked-stale', 110, 200)
        `)
        // Client-only token device.
        yield* db.run(sql`
          INSERT INTO device_client (id, name, role, platform, key, token_hash, worker_id, worker_key, time_created, time_last_seen)
          VALUES ('dev_phone', 'iPhone', 'client', 'ios', NULL, 'hash-phone', NULL, NULL, 120, 220)
        `)
        // Standalone paired and unpaired workers.
        yield* db.run(sql`INSERT INTO machine (id, key, time_created) VALUES ('apollo', 'wkey-apollo', 130)`)
        yield* db.run(sql`INSERT INTO machine (id, key, time_created) VALUES ('pending-box', NULL, 140)`)
        // Active and revoked legacy tokens.
        yield* db.run(sql`
          INSERT INTO device_legacy_token (id, token_hash, user_agent, first_seen, last_seen, revoked_at)
          VALUES ('old_active', 'hash-old-1', 'OpenCode-iOS/1.0', 150, 250, NULL)
        `)
        yield* db.run(sql`
          INSERT INTO device_legacy_token (id, token_hash, user_agent, first_seen, last_seen, revoked_at)
          VALUES ('old_revoked', 'hash-old-2', 'OpenCode-Web/1.0', 160, 260, 300)
        `)

        yield* DatabaseMigration.applyOnly(db, migrations.slice(targetIdx))

        const oldTables = yield* db.all<{ name: string }>(sql`
          SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('machine', 'device_client', 'device_legacy_token')
        `)
        expect(oldTables).toEqual([{ name: "machine" }])

        const rows = yield* db.all<Record<string, unknown>>(
          sql`SELECT * FROM device ORDER BY time_created, capability`,
        )
        expect(rows).toHaveLength(7)
        expect(rows[0]).toEqual({
          id: "dev_linked",
          name: "Mac Studio",
          capability: "client",
          worker_name: null,
          platform: "darwin/arm64",
          key: "ckey-linked",
          token_hash: null,
          legacy: 0,
          time_revoked: null,
          time_created: 110,
          time_last_seen: 200,
        })
        expect(rows[1]).toMatchObject({
          name: "mac-studio",
          capability: "worker",
          worker_name: "mac-studio",
          platform: "darwin/arm64",
          key: "wkey-linked-fresh",
          token_hash: null,
          legacy: 0,
          time_revoked: null,
          time_created: 110,
          time_last_seen: 200,
        })
        expect(String(rows[1].id).startsWith("dev_")).toBe(true)
        expect(rows[1].id).not.toBe("dev_linked")
        expect(rows[2]).toEqual({
          id: "dev_phone",
          name: "iPhone",
          capability: "client",
          worker_name: null,
          platform: "ios",
          key: null,
          token_hash: "hash-phone",
          legacy: 0,
          time_revoked: null,
          time_created: 120,
          time_last_seen: 220,
        })
        expect(rows[3]).toMatchObject({
          name: null,
          capability: "worker",
          worker_name: "apollo",
          key: "wkey-apollo",
          token_hash: null,
          legacy: 0,
          time_created: 130,
          time_last_seen: null,
        })
        expect(String(rows[3].id).startsWith("dev_")).toBe(true)
        expect(rows[4]).toMatchObject({
          capability: "worker",
          worker_name: "pending-box",
          key: null,
          legacy: 0,
          time_created: 140,
        })
        expect(String(rows[4].id).startsWith("dev_")).toBe(true)
        expect(rows[5]).toEqual({
          id: "old_active",
          name: null,
          capability: "client",
          worker_name: null,
          platform: "OpenCode-iOS/1.0",
          key: null,
          token_hash: "hash-old-1",
          legacy: 1,
          time_revoked: null,
          time_created: 150,
          time_last_seen: 250,
        })
        expect(rows[6]).toEqual({
          id: "old_revoked",
          name: null,
          capability: "client",
          worker_name: null,
          platform: "OpenCode-Web/1.0",
          key: null,
          token_hash: "hash-old-2",
          legacy: 1,
          time_revoked: 300,
          time_created: 160,
          time_last_seen: 260,
        })

        const indexes = (yield* db.all<{ name: string }>(sql`
          SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'device' AND name LIKE 'device_%' ORDER BY name
        `)).map((row) => row.name)
        expect(indexes).toEqual([
          "device_key_idx",
          "device_token_hash_idx",
          "device_worker_name_idx",
        ])
      }),
    )
  })

  test("splits dual-key and token+worker device rows in 20270102054232_device_separate_rows", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        const targetIdx = migrations.findIndex((m) => m.id === "20270102054232_device_separate_rows")
        expect(targetIdx).toBeGreaterThan(0)
        yield* DatabaseMigration.applyOnly(db, migrations.slice(0, targetIdx))

        // Token-only client with a linked worker (plus P2P client with both client_key and token_hash).
        yield* db.run(sql`
          INSERT INTO device (id, name, worker_name, platform, client_key, worker_key, token_hash, legacy, time_revoked, time_created, time_last_seen)
          VALUES
            ('dev_tok_dual', 'Web Laptop', 'web-laptop', 'linux/x64', NULL, 'wkey-tok', 'hash-tok', 0, NULL, 100, 150),
            ('dev_upgraded', 'iPhone', NULL, 'ios', 'ckey-iphone', NULL, 'hash-iphone', 0, NULL, 200, 250),
            ('dev_worker', 'GPU Box', 'gpu-box', 'linux/x64', NULL, 'wkey-gpu', NULL, 0, NULL, 300, 350)
        `)

        yield* DatabaseMigration.applyOnly(db, migrations.slice(targetIdx))

        const rows = yield* db.all<Record<string, unknown>>(
          sql`SELECT * FROM device ORDER BY time_created, capability`,
        )
        expect(rows).toHaveLength(4)
        expect(rows[0]).toMatchObject({
          id: "dev_tok_dual",
          name: "Web Laptop",
          capability: "client",
          worker_name: null,
          key: null,
          token_hash: "hash-tok",
        })
        expect(rows[1]).toMatchObject({
          name: "web-laptop",
          capability: "worker",
          worker_name: "web-laptop",
          platform: "linux/x64",
          key: "wkey-tok",
          token_hash: null,
        })
        expect(String(rows[1].id)).toMatch(/^dev_/)
        expect(rows[1].id).not.toBe("dev_tok_dual")
        expect(rows[2]).toMatchObject({
          id: "dev_upgraded",
          capability: "client",
          key: "ckey-iphone",
          token_hash: "hash-iphone",
          worker_name: null,
        })
        expect(rows[3]).toMatchObject({
          id: "dev_worker",
          name: "GPU Box",
          capability: "worker",
          worker_name: "gpu-box",
          key: "wkey-gpu",
          token_hash: null,
        })
      }),
    )
  })

  test("imports an existing Drizzle migration journal once", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(
          sql`CREATE TABLE __drizzle_migrations (id INTEGER PRIMARY KEY, hash text NOT NULL, created_at numeric, name text, applied_at TEXT)`,
        )
        yield* db.run(sql`
          INSERT INTO __drizzle_migrations (hash, created_at, name, applied_at)
          VALUES ('hash', 1, 'legacy', ${new Date().toISOString()})
        `)

        yield* DatabaseMigration.applyOnly(db, [])
        expect(yield* db.all(sql`SELECT id FROM migration`)).toEqual([{ id: "legacy" }])

        yield* db.run(sql`INSERT INTO migration (id, time_completed) VALUES ('existing', 1)`)
        yield* db.run(sql`UPDATE __drizzle_migrations SET name = 'ignored'`)
        yield* DatabaseMigration.applyOnly(db, [])
        expect(yield* db.all(sql`SELECT id FROM migration ORDER BY id`)).toEqual([{ id: "existing" }, { id: "legacy" }])
      }),
    )
  })

  test("renames a legacy blob table before creating the new blob schema", async () => {
    await run(
      Effect.gen(function* () {
        const db = yield* makeDb
        yield* db.run(sql`CREATE TABLE session_v2 (id TEXT PRIMARY KEY)`)
        yield* db.run(sql`CREATE TABLE blob (id TEXT PRIMARY KEY, data BLOB NOT NULL)`)
        yield* db.run(sql`INSERT INTO blob (id, data) VALUES ('legacy-id', X'0102')`)

        yield* DatabaseMigration.applyOnly(db, [blobMigration])

        const blobCols = (yield* db.all<{ name: string }>(sql`PRAGMA table_info('blob')`)).map((row) => row.name)
        expect(blobCols).toContain("hash")
        expect(yield* db.get(sql`SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'blob_ref'`)).toEqual({
          name: "blob_ref",
        })
        const legacyRows = yield* db.all<{ id: string; data: Uint8Array }>(sql`SELECT id, data FROM blob_v1_legacy`)
        expect(legacyRows).toHaveLength(1)
        expect(legacyRows[0].id).toBe("legacy-id")
        expect(Array.from(legacyRows[0].data)).toEqual([1, 2])
      }),
    )
  })
})

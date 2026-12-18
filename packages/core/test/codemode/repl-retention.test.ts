import { describe, expect } from "bun:test"
import { Context, Deferred, Effect, Layer, Option } from "effect"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { CodeModeReplRetention } from "@opencode/core/codemode/repl-retention"
import { CodeModeReplSessionTable } from "@opencode/core/codemode/sql"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionTable } from "@opencode/core/session/sql"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { tempGlobalLayer } from "../fixture/global"
import { testEffect } from "../lib/effect"

const it = testEffect(tempGlobalLayer)

const sessionID = Session.ID.make("ses_retention_boot")
const NOW = Date.parse("2026-12-05T12:00:00Z")

describe("CodeModeReplRetention", () => {
  it.live("sweeps persisted REPL state when it boots", () =>
    Effect.gen(function* () {
      const database = yield* Layer.build(Database.layer())
      const db = Context.get(database, Database.Service).db
      yield* db
        .insert(ProjectTable)
        .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(SessionTable)
        .values({
          id: sessionID,
          project_id: Project.ID.global,
          slug: "retention",
          directory: "/project",
          version: "test",
          time_created: NOW,
          time_updated: NOW,
        })
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(CodeModeReplSessionTable)
        .values({
          session_id: sessionID,
          visible_seq: 0,
          root_blob: Buffer.from("stale"),
          bytes: 5,
          time_updated: 0,
        })
        .run()
        .pipe(Effect.orDie)

      const real = yield* CodeModeRepl.make
      const swept = yield* Deferred.make<number>()
      const repl: CodeModeRepl.Interface = {
        ...real,
        sweepPersisted: (db, now) =>
          real.sweepPersisted(db, now).pipe(Effect.tap((count) => Deferred.succeed(swept, count))),
      }
      const layer = AppNodeBuilder.build(LayerNode.group([CodeModeReplRetention.node]), [
        Database.node.replace(Layer.succeedContext(database)),
        CodeModeRepl.node.replace(Layer.succeed(CodeModeRepl.Service, repl)),
      ])
      yield* Layer.build(layer)
      const ran = yield* Deferred.await(swept).pipe(Effect.timeoutOption("2 seconds"))
      expect(Option.isSome(ran)).toBe(true)
      expect(yield* db.select().from(CodeModeReplSessionTable).all().pipe(Effect.orDie)).toHaveLength(0)
    }).pipe(Effect.scoped),
  )
})

import { expect, test } from "bun:test"
import { $ } from "bun"
import Sqlite from "bun:sqlite"
import { join } from "node:path"
import { Effect } from "effect"
import { Database } from "@opencode/core/database/database"
import { Global } from "@opencode/util/global"
import { SessionSearchIndex } from "@opencode/core/session/search-index"
import { tmpdir } from "./fixture/tmpdir"

const node = Bun.which("node")
const script = join(import.meta.dir, "../script/history-archive.mjs")

async function fixture(dir: string) {
  const source = join(dir, "source.db")
  await Effect.runPromise(
    Effect.gen(function* () {
      const database = yield* Database.Service
      yield* SessionSearchIndex.ensure(database.db)
    }).pipe(
      Effect.provide(Database.layer({ path: source })),
      Effect.provideService(Global.Service, Global.make({ data: dir })),
      Effect.scoped,
    ),
  )
  const db = new Sqlite(source)
  db.exec(`
    PRAGMA foreign_keys=ON;
    PRAGMA wal_autocheckpoint=0;
    INSERT INTO project(id, worktree, time_created, time_updated, sandboxes) VALUES ('p','/',1,1,'[]');
    INSERT INTO session_v2(id, project_id, slug, directory, version, time_created, time_updated, time_archived)
      VALUES ('ses_old','p','old','/','test',1,2,3), ('ses_live','p','current','/','test',1,2,NULL);
    INSERT INTO session_message(id,session_id,type,seq,time_created,time_updated,data)
      VALUES ('msg_1','ses_old','assistant',1,1,2,'{"time":{"completed":2},"content":[{"type":"text","text":"inline"}]}');
    INSERT INTO session_part(message_id,session_id,ordinal,type,time_created,time_updated,data)
      VALUES ('msg_1','ses_old',0,'reasoning',1,2,'{"type":"reasoning","text":"stored separately"}');
    INSERT INTO instruction_blob VALUES ('baseline','1'),('later','2'),('other','3');
    INSERT INTO instruction_state VALUES ('ses_old',1,2,'{"key":"baseline"}','{}');
    INSERT INTO session_message(id,session_id,type,seq,time_created,time_updated,data)
      VALUES ('msg_2','ses_old','system',2,1,2,'{"metadata":{"notice":"instructions","instructionDelta":{"key":"later","old":"removed"}}}');
    INSERT INTO blob(hash,mime,bytes,data,time_created) VALUES ('pdf','application/pdf',4,x'25504446',1);
    INSERT INTO blob_ref VALUES ('ses_old','msg_1','pdf',1);
    INSERT INTO codemode_repl_blob VALUES ('state',2,x'0102');
    INSERT INTO codemode_repl_blob_ref VALUES ('ses_old','state');
    INSERT INTO event_sequence(aggregate_id,seq) VALUES ('ses_old',1);
    INSERT INTO event(id,aggregate_id,seq,type,data) VALUES ('evt_1','ses_old',1,'test','{}');
  `)
  return { db, source }
}

test.skipIf(!node)("offline archive includes WAL rows and restores them only into a new copy", async () => {
  await using dir = await tmpdir()
  const f = await fixture(dir.path)
  using db = f.db
  const run = (...args: string[]) => $`${node} ${script} ${args}`.cwd(dir.path).quiet().nothrow()
  expect((await run("save", f.source, "ses_live", "live")).exitCode).toBe(1)
  db.exec(`INSERT INTO automation(id,project_id,session_id,directory,name,trigger,tz,action,time_created,time_updated)
    VALUES ('a','p','ses_live','/','a','{}','UTC','{"type":"prompt","to":{"session":"ses_old"}}',1,1)`)
  const targeted = await run("save", f.source, "ses_old", "target")
  expect(targeted.stderr.toString()).toContain("dependencies in automation")
  expect(targeted.exitCode).toBe(1)
  db.exec("DELETE FROM automation")
  const saved = await run("save", f.source, "ses_old", "cold")
  expect(saved.exitCode, saved.stderr.toString()).toBe(0)
  const archive = saved.json().archive
  expect((await run("restore", f.source, archive, "conflict")).exitCode).toBe(1)
  expect(await Bun.file(join(dir.path, "conflict/opencode.db")).exists()).toBeFalse()
  db.exec(
    "DELETE FROM session_v2 WHERE id='ses_old'; DELETE FROM event_sequence WHERE aggregate_id='ses_old'; DELETE FROM instruction_blob; DELETE FROM blob; DELETE FROM codemode_repl_blob",
  )
  // Upgraded databases can have the same columns in a different physical order.
  db.exec("ALTER TABLE event DROP COLUMN created; ALTER TABLE event ADD COLUMN created INTEGER DEFAULT 0 NOT NULL")
  const result = await run("restore", f.source, archive, "restored")
  expect(result.exitCode, result.stderr.toString()).toBe(0)
  expect(result.json().sha256).toBe(saved.json().sha256)
  expect(db.query("SELECT id FROM session_v2").all()).toEqual([{ id: "ses_live" }])
  using copy = new Sqlite(join(dir.path, "restored/opencode.db"), { readonly: true })
  expect(copy.query("SELECT data FROM session_message WHERE id='msg_1'").get()).toMatchObject({
    data: expect.stringContaining("inline"),
  })
  expect(copy.query("SELECT data FROM session_part").get()).toMatchObject({
    data: expect.stringContaining("stored separately"),
  })
  expect(copy.query("SELECT id FROM event").get()).toEqual({ id: "evt_1" })
  expect(copy.query("SELECT hash FROM instruction_blob ORDER BY hash").all()).toEqual([
    { hash: "baseline" },
    { hash: "later" },
  ])
  expect(copy.query("SELECT hex(data) AS bytes FROM blob").get()).toEqual({ bytes: "25504446" })
  expect(copy.query("SELECT hex(data) AS bytes FROM codemode_repl_blob").get()).toEqual({ bytes: "0102" })
  expect(copy.query("SELECT count(*) AS n FROM session_search WHERE session_search MATCH 'inline'").get()).toEqual({
    n: 1,
  })
  expect((await run("restore", f.source, archive, "restored")).exitCode).toBe(1)
  await Bun.write(join(dir.path, "cut.gz"), (await Bun.file(join(dir.path, archive)).bytes()).subarray(0, -8))
  const cut = await run("restore", f.source, "cut.gz", "bad")
  expect(cut.stderr.toString()).toContain("unexpected end")
  expect(cut.exitCode).toBe(1)
  expect(await Bun.file(join(dir.path, "bad/opencode.db")).exists()).toBeFalse()
  // Gzip readers ignore a changed timestamp in the header. Check the file itself.
  const altered = await Bun.file(join(dir.path, archive)).bytes()
  altered[4] ^= 1
  await Bun.write(join(dir.path, archive), altered)
  const mismatch = await run("restore", f.source, archive, "mismatch")
  expect(mismatch.stderr.toString()).toContain("SHA-256 mismatch")
  expect(mismatch.exitCode).toBe(1)
})

test.skipIf(!node)("offload keeps ordinary active rows writable, then restores alongside later edits", async () => {
  await using dir = await tmpdir()
  const f = await fixture(dir.path)
  using db = f.db
  const run = (...args: string[]) => $`${node} ${script} ${args}`.cwd(dir.path).quiet().nothrow()
  db.exec("UPDATE session_v2 SET parent_id='ses_old' WHERE id='ses_live'")
  expect((await run("offload", f.source, "ses_old", "linked")).exitCode).toBe(1)
  expect(await Bun.file(join(dir.path, "linked/opencode.db")).exists()).toBeFalse()
  db.exec("UPDATE session_v2 SET parent_id=NULL")
  const result = await run("offload", f.source, "ses_old", "split")
  expect(result.exitCode, result.stderr.toString()).toBe(0)
  const split = result.json()
  expect(db.query("SELECT count(*) AS n FROM session_v2").get()).toEqual({ n: 2 })
  using current = new Sqlite(join(dir.path, split.output))
  expect(current.query("SELECT id FROM session_v2").all()).toEqual([{ id: "ses_live" }])
  expect(current.query("SELECT count(*) AS n FROM session_search WHERE session_search MATCH 'inline'").get()).toEqual({
    n: 0,
  })
  current.exec("UPDATE session_v2 SET title='new title' WHERE id='ses_live'")
  const recovered = await run("restore", split.output, split.archive, "recovered")
  expect(recovered.exitCode, recovered.stderr.toString()).toBe(0)
  using restored = new Sqlite(join(dir.path, recovered.json().output), { readonly: true })
  expect(restored.query("SELECT id,title FROM session_v2 ORDER BY id").all()).toEqual([
    { id: "ses_live", title: "new title" },
    { id: "ses_old", title: null },
  ])
  expect(restored.query("SELECT count(*) AS n FROM session_search WHERE session_search MATCH 'inline'").get()).toEqual({
    n: 1,
  })
  current.exec("UPDATE blob SET data = x'00'")
  expect((await run("restore", split.output, split.archive, "conflict")).exitCode).toBe(1)
  expect(await Bun.file(join(dir.path, "conflict/opencode.db")).exists()).toBeFalse()
})

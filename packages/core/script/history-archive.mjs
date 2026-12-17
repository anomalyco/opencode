// Node 24.10+. Standalone: no OpenCode service, dependencies or migrations.
import { createHash } from "node:crypto"
import { createReadStream, createWriteStream, linkSync, mkdirSync, rmSync } from "node:fs"
import { basename, join } from "node:path"
import { backup, DatabaseSync } from "node:sqlite"
import { pathToFileURL } from "node:url"
import { pipeline } from "node:stream/promises"
import { createGunzip, createGzip } from "node:zlib"

// Parents first. Use the same selection for saving, checking and restoring.
// Only these fixed names, never identifiers or statements from an archive, enter SQL.
const tables = {
  session_v2: "id",
  session_message: "session_id",
  session_part: "session_id",
  instruction_entry: "session_id",
  instruction_state: "session_id",
  session_asset: "session_id",
  codemode_repl_session: "session_id",
  event_sequence: "aggregate_id",
  event: "aggregate_id",
  blob_ref: "session_id",
  codemode_repl_blob_ref: "session_id",
}

// Shared rows are copied, never evicted. A release may garbage-collect unreferenced
// bytes before restore, or another session may still need exactly the same bytes.
const shared = {
  blob: "SELECT hash FROM blob_ref WHERE session_id = ?1",
  codemode_repl_blob: "SELECT hash FROM codemode_repl_blob_ref WHERE session_id = ?1",
  instruction_blob: `SELECT j.value FROM instruction_state s, json_each(s.initial_values) j WHERE s.session_id = ?1
    UNION SELECT j.value FROM instruction_state s, json_each(s.current_values) j WHERE s.session_id = ?1
    UNION SELECT j.value FROM session_message m, json_each(m.data, '$.metadata.instructionDelta') j
      WHERE m.session_id = ?1 AND m.type = 'system' AND json_extract(m.data,'$.metadata.notice') = 'instructions' AND j.value != 'removed'
    UNION SELECT j.value FROM event e, json_each(e.data, '$.delta') j
      WHERE e.aggregate_id = ?1 AND e.type GLOB 'session.instructions.updated*' AND j.value != 'removed'`,
}

// Both query paths have a single source: main (a backup), or live attached
// first to an empty in-memory connection. Keep shared lookups in that source.
function selection(name, schema) {
  const where = name in shared ? `hash IN (${shared[name]})` : `${tables[name]} = ?1`
  return `SELECT * FROM ${schema}.${name} WHERE ${where}`
}

function check(db) {
  const rows = db.prepare("PRAGMA integrity_check").all()
  if (rows.length !== 1 || rows[0].integrity_check !== "ok" || db.prepare("PRAGMA foreign_key_check").get())
    throw new Error("SQLite integrity check failed")
}

function eligible(db, id, schema = "main") {
  // A new cascade needs an explicit decision about whether its rows move too.
  const journal = db.prepare(`SELECT count(*) AS n, max(id) AS last FROM ${schema}.migration`).get()
  if (journal.n !== 78 || journal.last !== "20261211112203_session_asset")
    throw new Error("Unsupported migration journal")
  if (
    db.prepare(`SELECT 1 FROM ${schema}.sqlite_master WHERE type='table' AND name='session'`).get() &&
    !db
      .prepare(`SELECT 1 FROM ${schema}.kv WHERE key='migration.v1-v2' AND json_extract(value,'$.phase')='completed'`)
      .get()
  )
    throw new Error("Complete the legacy session migration first")
  const covered = new Set([...Object.keys(tables), "session_inbox", "blob_ref_v2"])
  const parents = Object.keys(tables)
    .map((name) => `'${name}'`)
    .join(",")
  const dependents = db
    .prepare(
      `SELECT DISTINCT m.name FROM ${schema}.sqlite_master m,
      pragma_foreign_key_list(m.name, '${schema}') fk
      WHERE m.type='table' AND fk."table" IN (${parents})`,
    )
    .all()
  for (const { name } of dependents) {
    if (!covered.has(name)) throw new Error(`Unsupported dependency: ${name}`)
  }
  if (
    db.prepare(`SELECT 1 FROM ${schema}.sqlite_master WHERE type='trigger' AND name NOT GLOB 'session_search_*'`).get()
  )
    throw new Error("Unexpected database trigger")
  const session = db
    .prepare(
      `SELECT id FROM session_v2 WHERE id = ? AND time_archived IS NOT NULL
    AND time_suspended IS NULL AND time_compacting IS NULL AND coalesce(time_busy, -1) <= coalesce(time_idle, -1)
    AND parent_id IS NULL AND fork_session_id IS NULL AND share_url IS NULL`,
    )
    .get(id)
  if (!session) throw new Error("Select an idle, archived, independent session")
  // Leave linked sessions and files with the DB that manages their lifetimes.
  for (const query of [
    "session_v2 WHERE parent_id = ?1 OR fork_session_id = ?1",
    "session_inbox WHERE session_id = ?1",
    "session_message WHERE session_id = ?1 AND ((type = 'assistant' AND json_extract(data,'$.time.completed') IS NULL) OR (type IN ('shell','compaction') AND json_extract(data,'$.status') = 'running'))",
    "job WHERE session_id = ?1 OR child_session_id = ?1",
    "automation WHERE session_id = ?1 OR json_extract(action,'$.to.session') = ?1",
    "artifact WHERE session_id = ?1",
    "blob_v2 WHERE session_id = ?1",
    "blob_ref_v2 WHERE session_id = ?1",
    "session_asset WHERE session_id = ?1 AND blob_id IS NOT NULL",
    "event_sequence WHERE aggregate_id = ?1 AND owner_id IS NOT NULL",
    "session_part p JOIN session_message m ON m.id = p.message_id WHERE (m.session_id = ?1) != (p.session_id = ?1)",
  ]) {
    if (db.prepare(`SELECT 1 FROM ${query} LIMIT 1`).get({ "?1": id }))
      throw new Error(`Session has pending work or dependencies in ${query.split(" ")[0]}`)
  }
}

// Fresh and upgraded copies may have the same columns in different orders.
// Use the destination's names and order for both insertion and comparison.
function columns(db, schema, name) {
  const names = (source) =>
    db
      .prepare(`PRAGMA ${source}.table_info(${name})`)
      .all()
      .map((row) => row.name)
  const local = names(schema)
  const archived = names("cold")
  if (!local.length || local.length !== archived.length || local.some((column) => !archived.includes(column)))
    throw new Error(`Schema mismatch: ${name}`)
  return local.map((column) => `"${column.replaceAll('"', '""')}"`).join(",")
}

function verify(db, id, schema = "main") {
  for (const [a, b] of [
    [schema, "cold"],
    ["cold", schema],
  ]) {
    if (db.prepare(`SELECT id FROM ${a}.migration EXCEPT SELECT id FROM ${b}.migration`).get())
      throw new Error("Migration mismatch")
  }
  for (const name of [...Object.keys(tables), ...Object.keys(shared)]) {
    const live = selection(name, schema)
    const cold = `SELECT ${columns(db, schema, name)} FROM cold.${name}`
    for (const sql of [`${live} EXCEPT ${cold}`, `${cold} EXCEPT ${live}`]) {
      if (db.prepare(sql).get({ "?1": id })) throw new Error(`Archive mismatch: ${name}`)
    }
  }
  for (const [name, refs] of Object.entries(shared)) {
    if (db.prepare(`${refs} EXCEPT SELECT hash FROM cold.${name}`).get({ "?1": id }))
      throw new Error(`Missing shared data: ${name}`)
  }
}

async function unpack(file, directory) {
  const path = join(directory, "session.sqlite")
  const hash = createHash("sha256")
  await pipeline(
    createReadStream(file),
    async function* (stream) {
      for await (const chunk of stream) {
        hash.update(chunk)
        yield chunk
      }
    },
    createGunzip(),
    createWriteStream(path, { flags: "wx", mode: 0o600 }),
  )
  const sha256 = hash.digest("hex")

  const db = new DatabaseSync(path, { readOnly: true })
  try {
    db.exec("PRAGMA trusted_schema = OFF")
    check(db)
    if (db.prepare("PRAGMA user_version").get().user_version !== 1) throw new Error("Unknown archive version")
    const sessions = db.prepare("SELECT id FROM session_v2 LIMIT 2").all()
    if (sessions.length !== 1 || typeof sessions[0].id !== "string") throw new Error("Expected one session")
    return { path, id: sessions[0].id, sha256 }
  } finally {
    db.close()
  }
}

async function save(db, id, directory, schema) {
  const raw = join(directory, "staging.sqlite")
  const file = join(directory, "partial.gz")
  db.prepare("ATTACH ? AS cold").run(raw)
  db.exec("BEGIN; PRAGMA cold.user_version = 1")
  eligible(db, id, schema)
  db.exec(`CREATE TABLE cold.migration AS SELECT id FROM ${schema}.migration`)
  for (const name of [...Object.keys(tables), ...Object.keys(shared)]) {
    db.prepare(`CREATE TABLE cold.${name} AS ${selection(name, schema)}`).run({ "?1": id })
  }
  db.exec("COMMIT; DETACH cold")
  await pipeline(
    createReadStream(raw),
    createGzip(),
    createWriteStream(file, { flags: "wx", mode: 0o600, flush: true }),
  )
  const archive = await unpack(file, directory)
  db.prepare("ATTACH ? AS cold").run(archive.path)
  verify(db, id, schema)
  db.exec("DETACH cold")
  const target = join(directory, `session-${archive.sha256}.sqlite.gz`)
  linkSync(file, target)
  for (const path of [file, raw, archive.path]) rmSync(path)
  return { id, sha256: archive.sha256, archive: target }
}

// A write always targets an unpublished snapshot, including committed WAL pages.
// Publish only a complete, verified file in a newly created private directory.
async function snapshot(source, directory, change) {
  const stage = join(directory, "partial.db")
  const output = join(directory, "opencode.db")
  const input = new DatabaseSync(source, { readOnly: true })
  const version = input.prepare("PRAGMA data_version")
  try {
    const before = version.get().data_version
    await backup(input, stage)
    const db = new DatabaseSync(stage)
    try {
      db.exec("PRAGMA foreign_keys = ON; PRAGMA synchronous = EXTRA")
      if (db.prepare("PRAGMA journal_mode = DELETE").get().journal_mode !== "delete")
        throw new Error("Could not detach snapshot from WAL")
      if (!db.prepare("PRAGMA foreign_keys").get().foreign_keys) throw new Error("Foreign keys unavailable")
      check(db)
      const result = await change(db)
      check(db)
      db.close()
      if (version.get().data_version !== before) throw new Error("Source changed during backup")
      linkSync(stage, output)
      rmSync(stage)
      return { ...result, output }
    } finally {
      if (db.isOpen) db.close()
    }
  } finally {
    input.close()
  }
}

async function restore(db, file, directory) {
  const archive = await unpack(file, directory)
  if (basename(file) !== `session-${archive.sha256}.sqlite.gz`) throw new Error("Archive SHA-256 mismatch")
  db.prepare("ATTACH ? AS cold").run(archive.path)
  db.exec("BEGIN IMMEDIATE")
  if (db.prepare("SELECT 1 FROM cold.sqlite_master WHERE type != 'table' OR sql NOT LIKE 'CREATE TABLE %'").get())
    throw new Error("Unexpected archive schema")
  for (const name of [...Object.keys(shared), ...Object.keys(tables)]) {
    const list = columns(db, "main", name)
    if (name in shared) {
      db.exec(
        `INSERT INTO main.${name} (${list}) SELECT ${list} FROM cold.${name} WHERE true ON CONFLICT(hash) DO NOTHING`,
      )
      continue
    }
    if (db.prepare(`SELECT 1 FROM main.${name} WHERE ${tables[name]} = ?`).get(archive.id))
      throw new Error(`Already present: ${name}`)
    db.prepare(`INSERT INTO main.${name} (${list}) SELECT ${list} FROM cold.${name} WHERE ${tables[name]} = ?`).run(
      archive.id,
    )
  }
  eligible(db, archive.id)
  verify(db, archive.id)
  db.exec("COMMIT; DETACH cold")
  rmSync(archive.path)
  return { id: archive.id, sha256: archive.sha256 }
}

// Only the private backup can reach this function. Publish the verified archive
// first so an interrupted run never leaves a reduced DB as its only output.
async function offload(db, id, directory) {
  const saved = await save(db, id, directory, "main")
  db.exec("BEGIN IMMEDIATE")
  db.prepare("DELETE FROM event_sequence WHERE aggregate_id = ?").run(id)
  if (db.prepare("DELETE FROM session_v2 WHERE id = ?").run(id).changes !== 1)
    throw new Error("Expected one archived session")
  for (const [name, key] of Object.entries(tables)) {
    if (db.prepare(`SELECT 1 FROM ${name} WHERE ${key} = ?`).get(id)) throw new Error(`Incomplete offload: ${name}`)
  }
  db.exec("COMMIT; VACUUM")
  return saved
}

export async function run(command, source, item, directory) {
  if (!directory || !item || !source || !["save", "offload", "restore"].includes(command))
    throw new Error("Usage: history-archive save|offload DB SESSION_ID NEW_DIR | restore DB ARCHIVE NEW_DIR")
  mkdirSync(directory, { mode: 0o700 })
  if (command === "offload") return snapshot(source, directory, (db) => offload(db, item, directory))
  if (command === "restore") return snapshot(source, directory, (db) => restore(db, item, directory))
  const db = new DatabaseSync(":memory:")
  try {
    db.prepare("ATTACH ? AS live").run(pathToFileURL(source).href + "?mode=ro")
    return await save(db, item, directory, "live")
  } finally {
    db.close()
  }
}

if (import.meta.main) {
  await run(...(process.argv.length === 6 ? process.argv.slice(2) : [])).then(
    (result) => console.log(JSON.stringify(result)),
    (error) => {
      console.error(error.message)
      process.exitCode = 1
    },
  )
}

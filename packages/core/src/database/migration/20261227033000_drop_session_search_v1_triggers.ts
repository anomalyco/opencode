import type { DatabaseMigration } from "../migration.js"

// Detach the synchronous v1 session search triggers and source view so writes stop touching FTS5 before
// SessionSearchIndex.ensure runs. Leave the session_search virtual table untouched so this succeeds on SQLite builds
// without FTS5 or contentless_delete; ensure recreates it at v2.
const migration: DatabaseMigration.Migration = {
  id: "20261227033000_drop_session_search_v1_triggers",
  statements: [
    "DROP TRIGGER IF EXISTS session_search_message_insert;",
    "DROP TRIGGER IF EXISTS session_search_message_update;",
    "DROP TRIGGER IF EXISTS session_search_message_delete;",
    "DROP TRIGGER IF EXISTS session_search_part_insert;",
    "DROP TRIGGER IF EXISTS session_search_part_update;",
    "DROP TRIGGER IF EXISTS session_search_part_delete;",
    "DROP TRIGGER IF EXISTS session_search_session_insert;",
    "DROP TRIGGER IF EXISTS session_search_session_update;",
    "DROP TRIGGER IF EXISTS session_search_session_delete;",
    "DROP TRIGGER IF EXISTS session_search_document_insert;",
    "DROP TRIGGER IF EXISTS session_search_document_delete;",
    "DROP VIEW IF EXISTS session_search_source;",
    "DELETE FROM kv WHERE key = 'session.search' AND json_valid(value) AND json_extract(value, '$.version') = 1;",
  ],
}

export default migration

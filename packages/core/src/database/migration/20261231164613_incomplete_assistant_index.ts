import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261231164613_incomplete_assistant_index",
  statements: [
    `CREATE INDEX \`session_message_incomplete_assistant_idx\` ON \`session_message\` (\`session_id\`,\`type\`,\`seq\`) WHERE "session_message"."type" = 'assistant' and case when json_valid("session_message"."data") then json_extract("session_message"."data", '$.time.completed') is null else 0 end;`,
  ],
}

export default migration

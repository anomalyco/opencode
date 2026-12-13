import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20260603040000_session_message_projection_order",
  statements: [
    // Pre-launch Session projections were written before durable event persistence
    // became unconditional, so they cannot be assigned truthful aggregate order.
    `DELETE FROM \`session_message\`;`,
    `ALTER TABLE \`session_message\` ADD COLUMN \`seq\` integer NOT NULL;`,
    `DROP INDEX IF EXISTS \`session_message_session_type_time_created_id_idx\`;`,
    `CREATE INDEX \`session_message_session_seq_idx\` ON \`session_message\` (\`session_id\`,\`seq\`);`,
    `CREATE INDEX \`session_message_session_type_seq_idx\` ON \`session_message\` (\`session_id\`,\`type\`,\`seq\`);`,
  ],
}

export default migration

import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20260622202450_simplify_session_input",
  statements: [
    `DELETE FROM \`session_context_epoch\`;`,
    `DELETE FROM \`session_input\`;`,
    `DELETE FROM \`session_message\`;`,
    `DELETE FROM \`event\`;`,
    `DELETE FROM \`event_sequence\`;`,
    `UPDATE \`session\` SET \`workspace_id\` = NULL WHERE \`workspace_id\` IS NOT NULL;`,
    `DELETE FROM \`workspace\`;`,
  ],
}

export default migration

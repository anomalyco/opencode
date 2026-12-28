import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261213121058_session_origin",
  statements: [
    `ALTER TABLE \`session_v2\` ADD \`origin_session_id\` text;`,
    `CREATE INDEX \`session_v2_origin_time_updated_idx\` ON \`session_v2\` (\`origin_session_id\`,\`time_updated\`);`,
    // Sessions `opencode.session.create` started before the column existed only say where they came from in their
    // first prompt's metadata: `metadata.origin` once it existed, the `sessionOrigin` key before it. A later prompt from
    // another session doesn't make it the origin, and a fork copies its source's first prompt, so both are left out.
    `UPDATE \`session_v2\` SET \`origin_session_id\` = (
      SELECT CASE
        WHEN json_extract(\`m\`.\`data\`, '$.metadata.origin.type') = 'session'
          THEN json_extract(\`m\`.\`data\`, '$.metadata.origin.sessionID')
        ELSE json_extract(\`m\`.\`data\`, '$.metadata.sessionOrigin.sessionID')
      END
      FROM \`session_message\` AS \`m\`
      WHERE \`m\`.\`session_id\` = \`session_v2\`.\`id\` AND \`m\`.\`type\` = 'user'
      ORDER BY \`m\`.\`seq\`
      LIMIT 1
    )
    WHERE \`parent_id\` IS NULL AND \`fork_session_id\` IS NULL;`,
    `UPDATE \`session_v2\` SET \`origin_session_id\` = NULL WHERE \`origin_session_id\` = \`id\`;`,
  ],
}

export default migration

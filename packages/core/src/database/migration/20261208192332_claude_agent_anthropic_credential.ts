import type { DatabaseMigration } from "../migration.js"

// Claude Agent was its own integration and is now a login method of Anthropic. An Anthropic connection that is
// already selected stays selected: it is pinned first, because rows saved without a flag select the newest one.
const migration: DatabaseMigration.Migration = {
  id: "20261208192332_claude_agent_anthropic_credential",
  statements: [
    `
        UPDATE \`credential\`
        SET \`active\` = 1
        WHERE \`id\` = (
            SELECT \`id\` FROM \`credential\`
            WHERE \`integration_id\` = 'anthropic'
            ORDER BY \`active\` DESC, \`time_created\` DESC, \`id\` DESC
            LIMIT 1
          )
          AND EXISTS (SELECT 1 FROM \`credential\` WHERE \`integration_id\` = 'claude-agent')
      `,
    `
        UPDATE \`credential\`
        SET \`active\` = 0
        WHERE \`integration_id\` = 'claude-agent'
          AND EXISTS (SELECT 1 FROM \`credential\` WHERE \`integration_id\` = 'anthropic')
      `,
    `UPDATE \`credential\` SET \`integration_id\` = 'anthropic' WHERE \`integration_id\` = 'claude-agent'`,
  ],
}

export default migration

import type { DatabaseMigration } from "../migration.js"

// Claude Agent was its own integration and provider and is now a login method of Anthropic. Where both were
// connected the Claude Agent login becomes Anthropic's selected one, so nobody moves to a paid API key unasked.
// Sessions that picked a Claude Agent model keep it under Anthropic.
const migration: DatabaseMigration.Migration = {
  id: "20261208192332_claude_agent_anthropic_credential",
  statements: [
    `
        UPDATE \`credential\`
        SET \`active\` = 0
        WHERE \`integration_id\` = 'anthropic'
          AND EXISTS (SELECT 1 FROM \`credential\` WHERE \`integration_id\` = 'claude-agent')
      `,
    `UPDATE \`credential\` SET \`integration_id\` = 'anthropic' WHERE \`integration_id\` = 'claude-agent'`,
    `
        UPDATE \`session_v2\`
        SET \`model\` = json_set(\`model\`, '$.providerID', 'anthropic')
        WHERE json_extract(\`model\`, '$.providerID') = 'claude-agent'
      `,
  ],
}

export default migration

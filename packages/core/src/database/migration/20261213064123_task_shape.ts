import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261213064123_task_shape",
  statements: [
    `
        CREATE TABLE \`task_dependency\` (
          \`blocked_id\` text NOT NULL,
          \`blocking_id\` text NOT NULL,
          CONSTRAINT \`task_dependency_pk\` PRIMARY KEY(\`blocked_id\`, \`blocking_id\`)
        );
      `,
    `ALTER TABLE \`task\` ADD \`active_form\` text;`,
    `ALTER TABLE \`task\` ADD \`metadata\` text;`,
    `CREATE INDEX \`task_dependency_blocking_idx\` ON \`task_dependency\` (\`blocking_id\`);`,
  ],
}

export default migration

import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261213061500_task_status_vocabulary",
  statements: [
    `
        DELETE FROM \`task\` WHERE \`status\` = 'cancelled';
      `,
  ],
}

export default migration
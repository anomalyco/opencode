import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20270101011822_device_linked_worker",
  statements: [
    `ALTER TABLE \`device_client\` ADD \`worker_id\` text;`,
    `ALTER TABLE \`device_client\` ADD \`worker_key\` text;`,
    `CREATE UNIQUE INDEX \`device_client_worker_id_idx\` ON \`device_client\` (\`worker_id\`);`,
    `CREATE UNIQUE INDEX \`device_client_worker_key_idx\` ON \`device_client\` (\`worker_key\`);`,
  ],
}

export default migration

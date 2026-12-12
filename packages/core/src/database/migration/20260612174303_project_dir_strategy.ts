import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20260612174303_project_dir_strategy",
  statements: [
    `ALTER TABLE \`project_directory\` ADD \`strategy\` text;`,
    `PRAGMA foreign_keys=OFF;`,
    `
        CREATE TABLE \`__new_project_directory\` (
          \`project_id\` text NOT NULL,
          \`directory\` text NOT NULL,
          \`type\` text,
          \`strategy\` text,
          \`time_created\` integer NOT NULL,
          CONSTRAINT \`project_directory_pk\` PRIMARY KEY(\`project_id\`, \`directory\`),
          CONSTRAINT \`fk_project_directory_project_id_project_id_fk\` FOREIGN KEY (\`project_id\`) REFERENCES \`project\`(\`id\`) ON DELETE CASCADE
        );
      `,
    `INSERT INTO \`__new_project_directory\`(\`project_id\`, \`directory\`, \`type\`, \`time_created\`) SELECT \`project_id\`, \`directory\`, \`type\`, \`time_created\` FROM \`project_directory\`;`,
    `DROP TABLE \`project_directory\`;`,
    `ALTER TABLE \`__new_project_directory\` RENAME TO \`project_directory\`;`,
    `PRAGMA foreign_keys=ON;`,
  ],
}

export default migration

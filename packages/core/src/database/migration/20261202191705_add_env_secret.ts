import { Effect } from "effect"
import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261202191705_add_env_secret",
  up(tx) {
    return Effect.gen(function* () {
      yield* tx.run(`
        CREATE TABLE \`env_secret\` (
          \`id\` text PRIMARY KEY,
          \`name\` text NOT NULL,
          \`scope\` text NOT NULL,
          \`scope_key\` text NOT NULL,
          \`project_id\` text,
          \`value\` text NOT NULL,
          \`time_created\` integer NOT NULL,
          \`time_updated\` integer NOT NULL,
          CONSTRAINT \`fk_env_secret_project_id_project_id_fk\` FOREIGN KEY (\`project_id\`) REFERENCES \`project\`(\`id\`) ON DELETE CASCADE
        );
      `)
      yield* tx.run(`CREATE UNIQUE INDEX \`env_secret_scope_key_name_idx\` ON \`env_secret\` (\`scope_key\`,\`name\`);`)
    })
  },
}

export default migration

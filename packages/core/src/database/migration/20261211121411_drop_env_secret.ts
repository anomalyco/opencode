import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261211121411_drop_env_secret",
  statements: [`DROP INDEX IF EXISTS \`env_secret_scope_key_name_idx\`;`, `DROP TABLE \`env_secret\`;`],
}

export default migration

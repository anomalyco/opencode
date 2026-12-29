import type { DatabaseMigration } from "../migration.js"

// The env_secrets experiment was removed. The table stays for downgrade compatibility, but nothing reads it anymore,
// so the values it stored in plain text are deleted.
const migration: DatabaseMigration.Migration = {
  id: "20261220221803_clear_env_secret",
  statements: ["DELETE FROM `env_secret`;"],
}

export default migration

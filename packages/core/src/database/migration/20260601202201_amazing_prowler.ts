import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20260601202201_amazing_prowler",
  statements: [`DROP TABLE \`permission\`;`],
}

export default migration

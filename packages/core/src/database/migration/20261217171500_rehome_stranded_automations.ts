import type { DatabaseMigration } from "../migration.js"

// Before automations followed a directory's new project identity, re-identifying a directory (for example a plain
// folder becoming a git repo) moved its sessions but left their automations under the old project. Every run of such
// an automation then fails because its session moved to another project, and nothing moves it later because the
// directory already resolves to the new project. Re-home those automations to their session's project when both the
// automation's directory and its old project's worktree lie inside that project's worktree.
const inside = (child: string, parent: string) =>
  `(${child} = ${parent} OR substr(${child}, 1, length(${parent}) + 1) IN (${parent} || '/', ${parent} || '\\'))`

const migration: DatabaseMigration.Migration = {
  id: "20261217171500_rehome_stranded_automations",
  statements: [
    `UPDATE \`automation\`
    SET \`project_id\` = (SELECT \`project_id\` FROM \`session_v2\` WHERE \`session_v2\`.\`id\` = \`automation\`.\`session_id\`)
    WHERE EXISTS (
      SELECT 1 FROM \`session_v2\`
      JOIN \`project\` AS \`next\` ON \`next\`.\`id\` = \`session_v2\`.\`project_id\`
      JOIN \`project\` AS \`previous\` ON \`previous\`.\`id\` = \`automation\`.\`project_id\`
      WHERE \`session_v2\`.\`id\` = \`automation\`.\`session_id\`
        AND \`session_v2\`.\`project_id\` <> \`automation\`.\`project_id\`
        AND ${inside("`automation`.`directory`", "`next`.`worktree`")}
        AND ${inside("`previous`.`worktree`", "`next`.`worktree`")}
    );`,
  ],
}

export default migration

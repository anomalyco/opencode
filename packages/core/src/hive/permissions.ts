export * as HivePermissions from "./permissions.js"

import { Hive } from "@opencode/schema/hive"
import { Permission } from "@opencode/schema/permission"
import { agentID } from "./paths.js"

/**
 * Order matters: Permission.evaluate is last-match-wins, so generic rules come first and specific ones after.
 * Command patterns are added after the blanket `*` deny so `git *` can override it.
 */
export function toRuleset(permissions: Hive.Permissions): Permission.Ruleset {
  return [
    ...rulesFor(["read"], permissions.read),
    ...rulesFor(["edit", "write", "patch"], permissions.edit),
    ...bashRules(permissions.bash),
    ...rulesFor(["webfetch", "websearch"], permissions.webfetch),
  ]
}

/** Orchestrators may dispatch only the subagents of their own swarm. */
export function orchestratorRules(swarm: string): Permission.Ruleset {
  return [
    { action: "subagent", resource: "*", effect: "deny" },
    { action: "subagent", resource: agentID(swarm, "*"), effect: "allow" },
  ]
}

/** Subagents cannot dispatch anything. */
export const subagentRules: Permission.Ruleset = [{ action: "subagent", resource: "*", effect: "deny" }]

/** Non-hive agents cannot dispatch hive agents. */
export const outsiderRules: Permission.Ruleset = [{ action: "subagent", resource: "hive/*", effect: "deny" }]

function rulesFor(actions: ReadonlyArray<string>, access: Hive.Access): Permission.Ruleset {
  return actions.map((action) => ({ action, resource: "*", effect: access }))
}

function bashRules(bash: Hive.BashAccess): Permission.Ruleset {
  if (typeof bash === "string") return rulesFor(["shell"], bash)
  return [
    { action: "shell", resource: "*", effect: "deny" },
    ...Object.entries(bash).map(([pattern, access]) => ({ action: "shell", resource: pattern, effect: access })),
  ]
}

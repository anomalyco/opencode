export * as HivePaths from "./paths.js"

import { Hive } from "@opencode/schema/hive"
import path from "path"

/** `config` is `Global.Service.config`. */
export const dirs = (config: string) => ({
  root: path.join(config, "hive"),
  swarms: path.join(config, "hive", "swarms"),
  stacks: path.join(config, "hive", "stacks"),
  state: path.join(config, "hive", "state.json"),
  settings: path.join(config, "hive", "settings.json"),
  agents: path.join(config, "agent", "hive"),
})

export const agentID = (swarm: string, agent: string) => `hive/${swarm}/${agent}`

export const parseAgentID = (id: string): { swarm: string; agent: string } | undefined => {
  const match = /^hive\/([^/]+)\/([^/]+)$/u.exec(id)
  if (match === null) return undefined
  return { swarm: match[1], agent: match[2] }
}

export const acpPrefix = "acp-"

/** Routes are `providerID/modelID[#variant]`, so the prefix check reads only the provider. */
export const isAcp = (route: string) => route.startsWith(acpPrefix)

export const emptyState: Hive.State = { routeKind: {}, pins: {} }

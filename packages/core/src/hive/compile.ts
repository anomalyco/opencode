export * as HiveCompile from "./compile.js"

import { Hive } from "@opencode/schema/hive"
import { Result, SchemaIssue, SchemaParser } from "effect"
import { agentID } from "./paths.js"
import { orchestratorRules, subagentRules, toRuleset } from "./permissions.js"

const decodeSwarmFile = SchemaParser.decodeUnknownResult(Hive.SwarmFile, { onExcessProperty: "error" })
const decodeStackFile = SchemaParser.decodeUnknownResult(Hive.StackFile, { onExcessProperty: "error" })
const formatIssue = SchemaIssue.makeFormatterStandardSchemaV1({ leafHook: SchemaIssue.defaultLeafHook })
const memoryLine = "Project memory index: .hive/STATE.md — read before exploring."

/** Decode + semantic validation. Messages name the failing field, e.g. `agents[2].permissions.bash: ...`. */
export function validateSwarm(input: unknown, path: string): Result.Result<Hive.Swarm, Hive.InvalidFile> {
  const decoded = Result.mapError(decodeSwarmFile(input), (issue) => invalid(path, issue))
  return Result.flatMap(decoded, (file) => normalizeSwarm(file, path))
}

export function validateStack(input: unknown, path: string): Result.Result<Hive.StackFile, Hive.InvalidFile> {
  const decoded = Result.mapError(decodeStackFile(input), (issue) => invalid(path, issue))
  return Result.flatMap(decoded, (file) => {
    if (Object.values(file.tiers).some((route) => route !== undefined)) return Result.succeed(file)
    return Result.fail(
      new Hive.InvalidFile({ path, message: "tiers: set at least one tier ($, $$, $$$ or $$$$) to a route." }),
    )
  })
}

/** Deterministic: same swarm in, byte-identical files out. Paths are relative to HivePaths.dirs().agents. */
export function compile(swarm: Hive.Swarm): ReadonlyArray<{ path: string; content: string }> {
  const orchestrators = swarm.orchestrators.map((orchestrator) => agentFile(swarm, orchestrator, true))
  const agents = swarm.agents.map((agent) => agentFile(swarm, agent, false))
  return [...orchestrators, ...agents, { path: `${swarm.name}/AGENTS.md`, content: indexFile(swarm) }]
}

function normalizeSwarm(file: Hive.SwarmFile, path: string): Result.Result<Hive.Swarm, Hive.InvalidFile> {
  if (file.orchestrator !== undefined && file.orchestrators !== undefined)
    return invalidField(path, "orchestrator", "use either orchestrator or orchestrators, not both.")
  if (file.orchestrator === undefined && file.orchestrators === undefined)
    return invalidField(
      path,
      "orchestrators",
      "define one orchestrator (orchestrator) or a non-empty list (orchestrators).",
    )
  const list = file.orchestrator === undefined ? (file.orchestrators ?? []) : [file.orchestrator]
  if (list.length === 0) return invalidField(path, "orchestrators", "must list at least one orchestrator.")

  const label = (index: number) => (file.orchestrator === undefined ? `orchestrators[${index}]` : "orchestrator")
  const marked = list.flatMap((orchestrator, index) => (orchestrator.default === true ? [index] : []))
  if (marked.length > 1)
    return invalidField(path, `${label(marked[1])}.default`, "only one orchestrator can be the default.")

  const named = [
    ...list.map((orchestrator, index) => ({ name: orchestrator.name, field: `${label(index)}.name` })),
    ...file.agents.map((agent, index) => ({ name: agent.name, field: `agents[${index}].name` })),
  ]
  // AGENTS.md is the compiled index file; "agents" would collide with it on case-insensitive filesystems.
  const reserved = named.find((entry) => entry.name.toLowerCase() === "agents")
  if (reserved !== undefined) return invalidField(path, reserved.field, `"${reserved.name}" is reserved.`)
  const duplicate = named.find((entry, index) => named.findIndex((other) => other.name === entry.name) !== index)
  if (duplicate !== undefined)
    return invalidField(path, duplicate.field, `"${duplicate.name}" is already used by another orchestrator or agent.`)

  const defaultIndex = marked.length === 1 ? marked[0] : 0
  return Result.succeed({
    name: file.name,
    description: file.description,
    maxParallel: file.maxParallel,
    orchestrators: list.map((orchestrator, index) => ({ ...orchestrator, default: index === defaultIndex })),
    agents: file.agents,
    builtin: false,
  })
}

function agentFile(swarm: Hive.Swarm, agent: Hive.Agent, orchestrator: boolean) {
  const prompt = agent.prompt?.trim()
  const rules = [...toRuleset(agent.permissions), ...(orchestrator ? orchestratorRules(swarm.name) : subagentRules)]
  const frontmatter = [
    "---",
    `description: ${quote(agent.description ?? agent.role)}`,
    `mode: ${orchestrator ? "primary" : "subagent"}`,
    "permissions:",
    ...rules.flatMap((rule) => [
      `  - action: ${quote(rule.action)}`,
      `    resource: ${quote(rule.resource)}`,
      `    effect: ${quote(rule.effect)}`,
    ]),
    "---",
  ]
  const header = orchestrator ? orchestratorHeader(swarm, agent) : [`Role: ${agent.role}`]
  const body = [...header, memoryLine, ...(prompt ? ["", prompt] : [])]
  return {
    path: `${swarm.name}/${agent.name}.md`,
    content: lf([...frontmatter, ...body].join("\n") + "\n"),
  }
}

function orchestratorHeader(swarm: Hive.Swarm, orchestrator: Hive.Agent) {
  const subagents = swarm.agents.map((agent) => `${agent.name}=${agentID(swarm.name, agent.name)}`).join(", ")
  const swarmLine = swarm.description === undefined ? swarm.name : `${swarm.name} — ${swarm.description}`
  return [
    `Role: ${orchestrator.role}`,
    `Swarm: ${swarmLine}`,
    `Run at most ${swarm.maxParallel} subagents at once.`,
    `Subagents: ${subagents || "none"}`,
  ]
}

function indexFile(swarm: Hive.Swarm) {
  const orchestratorRows = swarm.orchestrators.map(
    (orchestrator) =>
      `| ${cell(orchestrator.name)} | ${orchestrator.tier} | ${orchestrator.default ? "yes" : "no"} | ${cell(orchestrator.role)} |`,
  )
  const agentRows = swarm.agents.map(
    (agent) =>
      `| ${cell(agent.name)} | ${agent.tier} | ${cell(agent.role)} | ${agent.permissions.read} | ${agent.permissions.edit} | ${bash(agent.permissions.bash)} | ${agent.permissions.webfetch} |`,
  )
  return lf(
    [
      "---",
      `title: ${quote(swarm.name)}`,
      "type: swarm",
      "tags: [hive, swarm]",
      "---",
      "",
      `# ${swarm.name}`,
      "",
      ...(swarm.description === undefined ? [] : [swarm.description, ""]),
      "## Orchestrators",
      "",
      "| Name | Tier | Default | Role |",
      "| --- | --- | --- | --- |",
      ...orchestratorRows,
      "",
      "## Agents",
      "",
      "| Name | Tier | Role | Read | Edit | Bash | Webfetch |",
      "| --- | --- | --- | --- | --- | --- | --- |",
      ...agentRows,
      "",
    ].join("\n"),
  )
}

function bash(access: Hive.BashAccess) {
  if (typeof access === "string") return access
  const patterns = Object.entries(access).map(([pattern, value]) => `\`${pattern}\`: ${value}`)
  return cell(patterns.join(", ") || "deny")
}

function cell(text: string) {
  return text.replace(/\s*\r?\n\s*/gu, " ").replace(/\|/gu, "\\|")
}

function quote(value: string) {
  return JSON.stringify(value)
}

function lf(text: string) {
  return text.replace(/\r\n?/gu, "\n")
}

function invalid(path: string, issue: SchemaIssue.Issue) {
  const [first] = formatIssue(issue).issues
  const field = fieldPath(first.path ?? [])
  return new Hive.InvalidFile({ path, message: `${field}: ${first.message}` })
}

function invalidField(path: string, field: string, message: string) {
  return Result.fail(new Hive.InvalidFile({ path, message: `${field}: ${message}` }))
}

function fieldPath(segments: ReadonlyArray<PropertyKey | { readonly key: PropertyKey }>) {
  const text = segments.reduce<string>((acc, segment) => {
    const key = typeof segment === "object" ? segment.key : segment
    if (typeof key === "number") return `${acc}[${key}]`
    return acc === "" ? String(key) : `${acc}.${String(key)}`
  }, "")
  return text === "" ? "file" : text
}

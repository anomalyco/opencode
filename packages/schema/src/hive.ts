export * as Hive from "./hive.js"

import { Schema } from "effect"
import { ephemeral, inventory } from "./event.js"
import { optional, PositiveInt } from "./schema.js"
import { SessionID } from "./session-id.js"

/**
 * Hive: swarm profiles (orchestrators + subagents with cost tiers) routed through provider stacks.
 * Files live under `<global config>/hive/{swarms,stacks}/`; compiled agents under `<global config>/agent/hive/<swarm>/`.
 */

export const tiers = ["$", "$$", "$$$", "$$$$"] as const
export const Tier = Schema.Literals(tiers).annotate({ identifier: "Hive.Tier" })
export type Tier = typeof Tier.Type

// Lowercase so names are safe file names everywhere; Windows device names (con, nul, com1, ...) are rejected
// because `<name>.json` and `<name>/` cannot be created with them.
export const Name = Schema.String.check(
  Schema.isPattern(/^(?!(?:con|prn|aux|nul|com[0-9]|lpt[0-9])$)[a-z0-9][a-z0-9-]*$/u),
).annotate({
  identifier: "Hive.Name",
})
export type Name = typeof Name.Type

export const Access = Schema.Literals(["allow", "ask", "deny"]).annotate({ identifier: "Hive.Access" })
export type Access = typeof Access.Type

/** `bash` takes one access for every command, or a map from command pattern (`git *`) to access; unmatched commands are denied. */
export const BashAccess = Schema.Union([Access, Schema.Record(Schema.String, Access)]).annotate({
  identifier: "Hive.BashAccess",
})
export type BashAccess = typeof BashAccess.Type

export const Permissions = Schema.Struct({
  read: Access,
  edit: Access,
  bash: BashAccess,
  webfetch: Access,
}).annotate({ identifier: "Hive.Permissions" })
export interface Permissions extends Schema.Schema.Type<typeof Permissions> {}

const agentFields = {
  name: Name,
  tier: Tier,
  role: Schema.String.check(Schema.isNonEmpty()),
  description: Schema.String.pipe(optional),
  prompt: Schema.String.pipe(optional),
  permissions: Permissions,
}

export const Agent = Schema.Struct(agentFields).annotate({ identifier: "Hive.Agent" })
export interface Agent extends Schema.Schema.Type<typeof Agent> {}

export const Orchestrator = Schema.Struct({ ...agentFields, default: Schema.Boolean.pipe(optional) }).annotate({
  identifier: "Hive.Orchestrator",
})
export interface Orchestrator extends Schema.Schema.Type<typeof Orchestrator> {}

/** The swarm profile file as the user writes it. `orchestrator` is shorthand for a one-entry `orchestrators`. */
export const SwarmFile = Schema.Struct({
  name: Name,
  description: Schema.String.pipe(optional),
  maxParallel: PositiveInt,
  orchestrator: Orchestrator.pipe(optional),
  orchestrators: Schema.Array(Orchestrator).pipe(optional),
  agents: Schema.Array(Agent),
}).annotate({ identifier: "Hive.SwarmFile" })
export interface SwarmFile extends Schema.Schema.Type<typeof SwarmFile> {}

/** A validated swarm: orchestrators normalized to a list with exactly one default (the first one when none is marked). */
export const Swarm = Schema.Struct({
  name: Name,
  description: Schema.String.pipe(optional),
  maxParallel: PositiveInt,
  orchestrators: Schema.Array(Schema.Struct({ ...agentFields, default: Schema.Boolean })),
  agents: Schema.Array(Agent),
  builtin: Schema.Boolean,
}).annotate({ identifier: "Hive.Swarm" })
export interface Swarm extends Schema.Schema.Type<typeof Swarm> {}

/** A route is a model reference, `providerID/modelID` or `providerID/modelID#variant`. ACP harnesses are providers named `acp-<harness>`. */
export const Route = Schema.String.check(Schema.isPattern(/^[^/#]+\/[^#]+(?:#[^#]+)?$/u)).annotate({
  identifier: "Hive.Route",
})
export type Route = typeof Route.Type

/** The stack file as the user writes it. A missing tier falls back to the nearest lower tier, then the nearest higher one. */
export const StackFile = Schema.Struct({
  name: Name,
  description: Schema.String.pipe(optional),
  tiers: Schema.Struct({
    $: Route.pipe(optional),
    $$: Route.pipe(optional),
    $$$: Route.pipe(optional),
    $$$$: Route.pipe(optional),
  }),
}).annotate({ identifier: "Hive.StackFile" })
export interface StackFile extends Schema.Schema.Type<typeof StackFile> {}

export const RouteKind = Schema.Literals(["api", "acp"]).annotate({ identifier: "Hive.RouteKind" })
export type RouteKind = typeof RouteKind.Type

/** One model in a stack tier with every connection that reaches it. */
export const StackModel = Schema.Struct({
  /** Display name, such as "Claude Opus 5.5". */
  name: Schema.String,
  api: Schema.Array(Route),
  acp: Schema.Array(Route),
}).annotate({ identifier: "Hive.StackModel" })
export interface StackModel extends Schema.Schema.Type<typeof StackModel> {}

export const Stack = Schema.Struct({
  name: Schema.String,
  description: Schema.String.pipe(optional),
  /** `auto` stacks are generated per model maker from connected providers and detected harnesses; `custom` stacks come from files. */
  source: Schema.Literals(["auto", "custom"]),
  tiers: Schema.Struct({
    $: StackModel.pipe(optional),
    $$: StackModel.pipe(optional),
    $$$: StackModel.pipe(optional),
    $$$$: StackModel.pipe(optional),
  }),
  /** Why the stack cannot be selected; empty when it can. */
  problems: Schema.Array(Schema.String),
}).annotate({ identifier: "Hive.Stack" })
export interface Stack extends Schema.Schema.Type<typeof Stack> {}

/** Persisted in `<global config>/hive/state.json`. */
export const State = Schema.Struct({
  /** Active swarm; absent means "None (plain opencode)". */
  swarm: Name.pipe(optional),
  stack: Schema.String.pipe(optional),
  /** Per-stack route preference for models reachable both ways. Defaults to `acp`. */
  routeKind: Schema.Record(Schema.String, RouteKind),
  /** swarm name → agent name → pinned route. Cleared for every swarm when the stack changes. */
  pins: Schema.Record(Schema.String, Schema.Record(Schema.String, Route)),
}).annotate({ identifier: "Hive.State" })
export interface State extends Schema.Schema.Type<typeof State> {}

export const Harness = Schema.Struct({
  id: Name,
  /** Provider ID the harness appears under, `acp-<id>`. */
  providerID: Schema.String,
  command: Schema.String,
  args: Schema.Array(Schema.String),
  found: Schema.Boolean,
  /** `undefined` until the harness has answered `initialize`. */
  signedIn: Schema.Boolean.pipe(optional),
  models: Schema.Array(Schema.Struct({ id: Schema.String, name: Schema.String })),
  /** Whether the harness accepts HTTP MCP servers, which orchestrators routed to it need to dispatch subagents. */
  mcpHttp: Schema.Boolean.pipe(optional),
  problem: Schema.String.pipe(optional),
}).annotate({ identifier: "Hive.Harness" })
export interface Harness extends Schema.Schema.Type<typeof Harness> {}

/** User settings in `<global config>/hive/settings.json`: harness path overrides and extra harnesses. */
export const Settings = Schema.Struct({
  harnesses: Schema.Record(
    Schema.String,
    Schema.Struct({ command: Schema.String, args: Schema.Array(Schema.String).pipe(optional) }),
  ).pipe(optional),
}).annotate({ identifier: "Hive.Settings" })
export interface Settings extends Schema.Schema.Type<typeof Settings> {}

export const AgentView = Schema.Struct({
  /** Agent ID, `hive/<swarm>/<name>`. */
  id: Schema.String,
  name: Name,
  tier: Tier,
  role: Schema.String,
  description: Schema.String.pipe(optional),
  orchestrator: Schema.Boolean,
  default: Schema.Boolean,
  route: Route.pipe(optional),
  pinned: Schema.Boolean,
  problem: Schema.String.pipe(optional),
}).annotate({ identifier: "Hive.AgentView" })
export interface AgentView extends Schema.Schema.Type<typeof AgentView> {}

export const Status = Schema.Struct({
  state: State,
  swarms: Schema.Array(Schema.Struct({ name: Name, description: Schema.String.pipe(optional), builtin: Schema.Boolean })),
  stacks: Schema.Array(Stack),
  harnesses: Schema.Array(Harness),
  /** The active swarm's agents with their resolved routes; empty when no swarm is active. */
  agents: Schema.Array(AgentView),
  maxParallel: PositiveInt.pipe(optional),
}).annotate({ identifier: "Hive.Status" })
export interface Status extends Schema.Schema.Type<typeof Status> {}

/** A validation failure, reported to the user as one toast. */
export class InvalidFile extends Schema.TaggedError<InvalidFile>()("Hive.InvalidFile", {
  path: Schema.String,
  message: Schema.String,
}) {}

const Updated = ephemeral({ type: "hive.updated", schema: {} })

/**
 * A dispatch whose route failed with an error that cannot be retried, a usage limit, or a long retry wait.
 * Its work waits until the user answers with `experimental.hive.reroute`.
 */
const RerouteRequested = ephemeral({
  type: "hive.reroute.requested",
  schema: {
    id: Schema.String,
    sessionID: SessionID,
    agentID: Schema.String,
    route: Route,
    error: Schema.String,
  },
})

const RerouteResolved = ephemeral({ type: "hive.reroute.resolved", schema: { id: Schema.String } })

/** Something the user should know about, shown once as a toast; never written to a session transcript. */
const Notice = ephemeral({
  type: "hive.notice",
  schema: { variant: Schema.Literals(["info", "warning", "error"]), message: Schema.String },
})

export const Event = {
  Updated,
  RerouteRequested,
  RerouteResolved,
  Notice,
  Definitions: inventory(Updated, RerouteRequested, RerouteResolved, Notice),
}

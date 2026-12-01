export * as ProjectEnvironment from "./environment.js"

import { Schema } from "effect"
import { NonNegativeInt, optional } from "./schema.js"

export class Isolation extends Schema.Class<Isolation>("ProjectEnvironment.Isolation")({
  provider: Schema.Literals(["local", "worktree", "sandbox", "container"]).annotate({
    description: "Where the project's commands and tools run.",
  }),
  network: Schema.Literals(["open", "restricted", "none"]).annotate({
    description: "Network policy applied to commands and tools in this environment.",
  }),
  allow: Schema.String.pipe(Schema.Array, optional).annotate({
    description: "Hosts allowed outbound when the network policy is restricted.",
  }),
  filesystem: Schema.Literals(["location", "project", "sandbox"]).annotate({
    description: "How far file access extends beyond the working directory.",
  }),
}) {}

export class Toolchain extends Schema.Class<Toolchain>("ProjectEnvironment.Toolchain")({
  runtime: Schema.String.pipe(optional).annotate({
    description: "Runtime the project targets, such as bun, node or python3.",
  }),
  packageManager: Schema.String.pipe(optional).annotate({
    description: "Package manager the declared commands assume.",
  }),
  versions: Schema.Record(Schema.String, Schema.String).pipe(optional).annotate({
    description: "Tool versions the project expects, keyed by tool name.",
  }),
}) {}

export class Commands extends Schema.Class<Commands>("ProjectEnvironment.Commands")({
  install: Schema.String.pipe(optional),
  build: Schema.String.pipe(optional),
  test: Schema.String.pipe(optional),
  lint: Schema.String.pipe(optional),
  typecheck: Schema.String.pipe(optional),
  dev: Schema.String.pipe(optional),
}) {}

export class Capabilities extends Schema.Class<Capabilities>("ProjectEnvironment.Capabilities")({
  skills: Schema.String.pipe(Schema.Array, optional).annotate({
    description: "Skill IDs the project expects to have available.",
  }),
  plugins: Schema.String.pipe(Schema.Array, optional).annotate({
    description: "Plugin package specs the project expects to have installed.",
  }),
  mcp: Schema.String.pipe(Schema.Array, optional).annotate({
    description: "MCP server names the project expects to have configured.",
  }),
}) {}

export class BootstrapCheck extends Schema.Class<BootstrapCheck>("ProjectEnvironment.BootstrapCheck")({
  command: Schema.String.annotate({ description: "The command that was run verbatim." }),
  ok: Schema.Boolean.annotate({ description: "Whether the command exited successfully." }),
  durationMs: NonNegativeInt.annotate({ description: "How long the command took, in milliseconds." }),
  output: Schema.String.pipe(optional).annotate({
    description: "A short excerpt of the command output, when it helps explain a failure.",
  }),
}) {}

export class Bootstrap extends Schema.Class<Bootstrap>("ProjectEnvironment.Bootstrap")({
  verifiedAt: NonNegativeInt.pipe(optional).annotate({
    description: "Epoch milliseconds of the last successful verification.",
  }),
  checks: Schema.Array(BootstrapCheck).annotate({
    description: "Commands run to verify the environment, in execution order.",
  }),
}) {}

export class Manifest extends Schema.Class<Manifest>("ProjectEnvironment")({
  schemaVersion: Schema.Literal(1).annotate({
    description: "Manifest format version. Only 1 is currently accepted.",
  }),
  isolation: Isolation,
  toolchain: Toolchain.pipe(optional),
  commands: Commands.pipe(optional),
  ports: Schema.Array(Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 65535 })))
    .pipe(optional)
    .annotate({ description: "Ports the project needs while running." }),
  capabilities: Capabilities.pipe(optional),
  variables: Schema.Record(Schema.String, Schema.String).pipe(optional).annotate({
    description:
      "Environment variable names mapped to descriptions of what they hold. Never store secret values here.",
  }),
  bootstrap: Bootstrap.pipe(optional),
}) {}

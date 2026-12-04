export * as Sandbox from "./sandbox.js"

import { Schema } from "effect"
import { ConfigSandbox } from "./config/sandbox.js"
import { AbsolutePath, optional } from "./schema.js"

export const Backend = Schema.Literal("mxc").annotate({ identifier: "Sandbox.Backend" })
export type Backend = typeof Backend.Type

export const Mount = Schema.Struct({
  host: Schema.String.annotate({ description: "Absolute host directory shared read-write with the sandbox" }),
  guest: Schema.String.pipe(optional).annotate({
    description:
      "Path at which the sandboxed command sees the host directory; absent when the host path cannot be mapped",
  }),
}).annotate({ identifier: "Sandbox.Mount" })
export interface Mount extends Schema.Schema.Type<typeof Mount> {}

export const Network = Schema.Struct({
  egress: Schema.Struct({
    default: Schema.Literals(["allow", "deny"]),
    allow: ConfigSandbox.NetworkRule.pipe(Schema.Array),
    deny: ConfigSandbox.NetworkRule.pipe(Schema.Array),
  }),
  ingress: Schema.Struct({
    default: Schema.Literals(["allow", "deny"]),
    host_loopback: Schema.Literals(["allow", "deny"]),
  }),
}).annotate({ identifier: "Sandbox.Network" })
export interface Network extends Schema.Schema.Type<typeof Network> {}

export const Ui = Schema.Struct({
  disable: Schema.Boolean.annotate({
    description: "Whether the sandboxed process is denied all window (win32k) access",
  }),
  clipboard: Schema.Literals(["none", "read", "write", "all"]).annotate({
    description: "Clipboard access the sandboxed process keeps",
  }),
  injection: Schema.Boolean.annotate({ description: "Whether the sandboxed process may inject synthetic input" }),
}).annotate({ identifier: "Sandbox.Ui" })
export interface Ui extends Schema.Schema.Type<typeof Ui> {}

export const Policy = Schema.Struct({
  backend: Backend,
  containment: ConfigSandbox.Containment,
  image: Schema.String.pipe(optional).annotate({ description: "Guest image; present for microvm containment" }),
  shell: Schema.String.annotate({
    description:
      "Shell that runs each command line: a guest shell for microvm containment, a host executable for processcontainer",
  }),
  mount: Mount.annotate({ description: "Host directory shared read-write with the sandbox" }),
  readonly_paths: Schema.String.pipe(Schema.Array),
  denied_paths: Schema.String.pipe(Schema.Array),
  pass_env: Schema.String.pipe(Schema.Array).annotate({
    description: "Host environment variables passed through to the sandboxed command",
  }),
  environment: Schema.String.pipe(Schema.Array).annotate({
    description: "Names of the environment variables the config sets in the sandbox; values are withheld",
  }),
  network: Network.annotate({ description: "Effective network policy" }),
  ui: Ui.pipe(optional).annotate({ description: "UI policy; present for processcontainer containment" }),
  launcher: Schema.String.pipe(optional).annotate({
    description: "Resolved launcher executable; absent when it cannot be found",
  }),
}).annotate({ identifier: "Sandbox.Policy" })
export interface Policy extends Schema.Schema.Type<typeof Policy> {}

export const Status = Schema.Struct({
  enabled: Schema.Boolean.annotate({ description: "Whether shell commands at the location run in the sandbox" }),
  source: AbsolutePath.pipe(optional).annotate({
    description: "Config file that sets the effective `experimental.sandbox` value; absent when no file sets it",
  }),
  policy: Policy.pipe(optional).annotate({ description: "Effective policy; present while the sandbox is enabled" }),
  problems: Schema.String.pipe(Schema.Array).annotate({
    description: "Problems that fail sandboxed commands before launch. Commands never fall back to the host.",
  }),
}).annotate({ identifier: "Sandbox.Status" })
export interface Status extends Schema.Schema.Type<typeof Status> {}

export * as ConfigSandbox from "./sandbox.js"

import { Schema } from "effect"
import { optional, PositiveInt } from "../schema.js"

export class NetworkPeer extends Schema.Class<NetworkPeer>("Config.Sandbox.NetworkPeer")({
  cidr: Schema.String.annotate({ description: "CIDR block of the peer, for example 10.0.0.0/8" }),
  except: Schema.String.pipe(Schema.Array, optional).annotate({
    description: "CIDR blocks inside `cidr` that the rule does not cover",
  }),
}) {}

export class NetworkPort extends Schema.Class<NetworkPort>("Config.Sandbox.NetworkPort")({
  port: PositiveInt.pipe(optional).annotate({ description: "Port, or the first port of a range" }),
  end_port: PositiveInt.pipe(optional).annotate({ description: "Last port of a range that starts at `port`" }),
  protocol: Schema.Literals(["tcp", "udp", "icmp", "any"]).pipe(optional).annotate({
    description: 'Protocol the rule covers (default: "any")',
  }),
}) {}

export class NetworkRule extends Schema.Class<NetworkRule>("Config.Sandbox.NetworkRule")({
  to: NetworkPeer.pipe(Schema.Array, optional).annotate({
    description: "Peers the rule covers; any address if omitted",
  }),
  ports: NetworkPort.pipe(Schema.Array, optional).annotate({
    description: "Ports the rule covers; any port if omitted",
  }),
}) {}

export class NetworkEgress extends Schema.Class<NetworkEgress>("Config.Sandbox.NetworkEgress")({
  default: Schema.Literals(["allow", "deny"]).pipe(optional).annotate({
    description: 'Outbound traffic that no rule matches (default: "deny")',
  }),
  allow: NetworkRule.pipe(Schema.Array, optional).annotate({ description: "Outbound traffic to allow" }),
  deny: NetworkRule.pipe(Schema.Array, optional).annotate({ description: "Outbound traffic to deny" }),
}) {}

export class NetworkIngress extends Schema.Class<NetworkIngress>("Config.Sandbox.NetworkIngress")({
  default: Schema.Literals(["allow", "deny"]).pipe(optional).annotate({
    description: 'Inbound traffic (default: "deny")',
  }),
  host_loopback: Schema.Literals(["allow", "deny"]).pipe(optional).annotate({
    description: 'Whether sandboxed commands can reach the host\'s loopback interface (default: "deny")',
  }),
}) {}

export class Network extends Schema.Class<Network>("Config.Sandbox.Network")({
  egress: NetworkEgress.pipe(optional),
  ingress: NetworkIngress.pipe(optional),
}) {}

export const Containment = Schema.Literals(["microvm", "processcontainer"])
export type Containment = typeof Containment.Type

// MXC's UI policy. Only a process container enforces it; MXC rejects it for a microVM, which has no UI.
export class Ui extends Schema.Class<Ui>("Config.Sandbox.Ui")({
  disable: Schema.Boolean.pipe(optional).annotate({
    description:
      "Deny all window (win32k) access (default: false). PowerShell, git and most other tools fail to start without it",
  }),
  clipboard: Schema.Literals(["none", "read", "write", "all"]).pipe(optional).annotate({
    description: 'Clipboard access sandboxed commands keep (default: "none")',
  }),
  injection: Schema.Boolean.pipe(optional).annotate({
    description: "Whether sandboxed commands may inject synthetic keyboard and mouse input (default: false)",
  }),
}) {}

// MXC (https://github.com/microsoft/mxc) runs each command in a fresh, disposable sandbox and reuses no state between
// commands: `microvm` boots an NVX Linux microVM, and `processcontainer` confines a host process to the paths and
// network access the policy grants.
export class Mxc extends Schema.Class<Mxc>("Config.Sandbox.Mxc")({
  backend: Schema.Literal("mxc").annotate({ description: "Sandbox backend. Only MXC is supported" }),
  enabled: Schema.Boolean.pipe(optional).annotate({
    description: "Set to false to keep these settings but run shell commands on the host (default: true)",
  }),
  containment: Containment.pipe(optional).annotate({
    description:
      'MXC containment: "microvm" runs commands in a Linux microVM, "processcontainer" in a Windows process container (default: "microvm")',
  }),
  shell: Schema.String.pipe(optional).annotate({
    description:
      'Shell that runs each command: a guest shell for microvm (default: "/bin/sh"), a host executable for processcontainer (default: Windows PowerShell)',
  }),
  pass_env: Schema.String.pipe(Schema.Array, optional).annotate({
    description: "Names of host environment variables to pass into the sandbox",
  }),
  environment: Schema.Record(Schema.String, Schema.String).pipe(optional).annotate({
    description: "Environment variables to set in the sandbox",
  }),
  image: Schema.String.pipe(optional).annotate({
    description:
      'microvm only. Registry image the microVM runs, including the registry host (default: "public.ecr.aws/docker/library/alpine:3")',
  }),
  mount: Schema.String.pipe(optional).annotate({
    description:
      "Host directory shared read-write with the sandbox, relative to the project directory, which it must contain (default: the project directory)",
  }),
  readonly_paths: Schema.String.pipe(Schema.Array, optional).annotate({
    description: "Host paths the sandbox can read",
  }),
  denied_paths: Schema.String.pipe(Schema.Array, optional).annotate({
    description: "Host paths the sandbox cannot access",
  }),
  network: Network.pipe(optional).annotate({
    description: "Network access of sandboxed commands, which is denied by default",
  }),
  ui: Ui.pipe(optional).annotate({ description: "processcontainer only. Window and desktop access" }),
}) {}

export const Info = Schema.Union([Schema.Literal(false), Mxc])
export type Info = typeof Info.Type

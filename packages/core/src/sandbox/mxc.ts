export * as MxcSandbox from "./mxc.js"

import { createRequire } from "node:module"
import fs from "node:fs"
import path from "node:path"
import { Effect, Redacted, Result } from "effect"
import { systemError } from "effect/PlatformError"
import { ChildProcess } from "effect/process"
import { make, type ChildProcessSpawner } from "effect/process/ChildProcessSpawner"
import type { ConfigSandbox } from "@opencode/schema/config/sandbox"
import type { Sandbox } from "@opencode/schema/sandbox"
import { FSUtil } from "@opencode/util/fs-util"
import { ShellSelect } from "../shell/select.js"
import { which } from "../util/which.js"

// The MXC wire contracts (https://github.com/microsoft/mxc/tree/main/docs/containment-policy). MicroVMs exist only in
// the `1.1.0-alpha` development contract, which needs the executor's `--experimental` opt-in; process containers use
// the published `1.0.0` contract. Only the fields this integration sends are modeled.
interface NetworkPeerWire {
  readonly cidr: string
  readonly except?: readonly string[]
}

interface NetworkPortWire {
  readonly port?: number
  readonly endPort?: number
  readonly protocol?: "tcp" | "udp" | "icmp" | "any"
}

interface NetworkRuleWire {
  readonly to?: readonly NetworkPeerWire[]
  readonly ports?: readonly NetworkPortWire[]
}

interface ProcessWire {
  readonly commandLine: string
  readonly cwd: string
  readonly env?: readonly string[]
  readonly inheritDefaultEnv?: true
  readonly timeout: number
}

interface PolicyWire {
  readonly filesystem: {
    readonly readwritePaths: readonly string[]
    readonly readonlyPaths?: readonly string[]
    readonly deniedPaths?: readonly string[]
  }
  readonly network: {
    readonly egress: {
      readonly default: "allow" | "deny"
      readonly allow?: readonly NetworkRuleWire[]
      readonly deny?: readonly NetworkRuleWire[]
    }
    readonly ingress: {
      readonly default: "allow" | "deny"
      readonly hostLoopback: "allow" | "deny"
    }
  }
  readonly lifecycle: { readonly destroyOnExit: true; readonly preservePolicy: false }
}

type RequestWire =
  | (PolicyWire & {
      readonly version: "1.1.0-alpha"
      readonly containment: "microvm"
      readonly microvm: { readonly image: string }
      readonly process: ProcessWire
    })
  | (PolicyWire & {
      readonly version: "1.0.0"
      readonly containment: "processcontainer"
      readonly process: ProcessWire
      readonly ui: Sandbox.Ui
    })

// MXC limits a microVM command to one hour, so its requests set that limit. Callers enforce their own timeouts by
// stopping the launcher; this only bounds commands that run without one, such as background commands. A process
// container has no such limit, so its requests disable the wire timeout and those commands run until they exit.
export const WIRE_TIMEOUT_MS = 3_600_000

// NVX has no built-in guest image and MXC requires one in every request, so an omitted `image` falls back to Alpine.
// NVX pulls the image on this host, so this is AWS ECR Public's mirror of the Docker official image rather than Docker
// Hub, which limits anonymous pulls per IP.
const DEFAULT_IMAGE = "public.ecr.aws/docker/library/alpine:3"

// MXC runs a microVM's command line with the guest's POSIX shell.
const DEFAULT_GUEST_SHELL = "/bin/sh"

// Windows PowerShell ships with every Windows release and starts inside a process container, unlike the Microsoft Store
// build of PowerShell 7 or Git Bash.
const DEFAULT_HOST_SHELL = path.win32.join(
  process.env.SystemRoot ?? "C:\\Windows",
  "System32",
  "WindowsPowerShell",
  "v1.0",
  "powershell.exe",
)

// The optional package with the signed NVX runtime that `wxc-exec` needs to boot microVMs, and the variable that points
// `wxc-exec` at its directory.
const NVX_RUNTIME = "@microsoft/mxc-sdk-nvx-runtime-win32-x64"
const NVX_RUNTIME_VARIABLE = "ACI_EDGE_SANDBOXES_AGENT_ARTIFACTS_DIR"

// Variables opencode sets for agent commands. They carry no host state, so sandboxed commands get them too.
const AGENT_ENV = ["AGENT", "AI_AGENT", "OPENCODE", "OPENCODE_SESSION_ID"]

/**
 * Returns a spawner that runs each command in a fresh, disposable MXC sandbox: an NVX microVM or a Windows process
 * container, as the config's containment selects.
 *
 * Commands run through the `wxc-exec` executor that `@microsoft/mxc-sdk` bundles, spawned with `launcher`, rather than
 * the SDK's in-process `dev.spawnJson`, whose native stdio needs a newer Node.js than Bun reports. The returned handle
 * is the launcher's, so its pid, output streams and exit code are the launcher's. Stopping it kills the launcher's
 * process tree, which ends the microVM or the process container.
 */
export const spawner = Effect.fn("MxcSandbox.spawner")(function* (input: {
  readonly config: ConfigSandbox.Mxc
  readonly directory: string
  readonly launcher: ChildProcessSpawner["Service"]
}) {
  const checked = preflight(input.config, input.directory)
  const launcher = checked.launcher
  if (launcher === undefined || checked.problems.length > 0)
    return yield* Effect.fail(spawnError("create", checked.problems[0]))
  // The development contract of microVM requests needs the executor's opt-in to experimental backends.
  const microvm = containment(input.config) === "microvm"
  const runtime = microvm ? launcher.runtime : undefined

  return make((command) =>
    Effect.gen(function* () {
      if (command._tag !== "StandardCommand")
        return yield* Effect.fail(spawnError("spawn", "piped commands are unsupported by MXC"))
      if (command.options.additionalFds)
        return yield* Effect.fail(spawnError("spawn", "additional file descriptors are unsupported by MXC"))
      if (command.options.stdin !== undefined && command.options.stdin !== "ignore")
        return yield* Effect.fail(spawnError("spawn", "stdin is unsupported by the MXC one-shot exec contract"))

      const configBase64 = yield* Effect.try({
        try: () => {
          const cwd = FSUtil.resolve(path.resolve(command.options.cwd ?? checked.mount))
          if (!FSUtil.contains(checked.mount, cwd))
            throw new Error(`MXC working directory is outside the configured mount: ${cwd}`)
          const request = buildRequest({ command, config: input.config, mount: checked.mount, cwd })
          return Buffer.from(JSON.stringify(request), "utf8").toString("base64")
        },
        catch: (cause) => spawnError("spawn", errorMessage(cause), cause),
      })

      return yield* input.launcher.spawn(
        ChildProcess.make(
          launcher.executable,
          [...(microvm ? ["--experimental"] : []), "--config-base64", configBase64],
          {
            stdin: "ignore",
            detached: command.options.detached,
            killSignal: command.options.killSignal,
            forceKillAfter: command.options.forceKillAfter,
            ...(runtime === undefined ? {} : { env: { [NVX_RUNTIME_VARIABLE]: runtime }, extendEnv: true }),
          },
        ),
      )
    }),
  )
})

/** The MXC containment that runs commands under `config`. */
export function containment(config: ConfigSandbox.Mxc) {
  return config.containment ?? "microvm"
}

/** The shell that runs each command line: a guest shell for a microVM, a host executable for a process container. */
export function shell(config: ConfigSandbox.Mxc) {
  if (containment(config) === "microvm") return config.shell ?? DEFAULT_GUEST_SHELL
  if (config.shell === undefined) return DEFAULT_HOST_SHELL
  return path.isAbsolute(config.shell) ? config.shell : (which(config.shell) ?? config.shell)
}

/** Resolves the policy MXC enforces on commands run from `directory`, and the problems that fail them before launch. */
export function inspect(input: { readonly config: ConfigSandbox.Mxc; readonly directory: string }) {
  const checked = preflight(input.config, input.directory)
  const shared = {
    backend: "mxc" as const,
    shell: shell(input.config),
    readonly_paths: input.config.readonly_paths ?? [],
    denied_paths: input.config.denied_paths ?? [],
    pass_env: input.config.pass_env ?? [],
    environment: Object.keys(input.config.environment ?? {}),
    network: effectiveNetwork(input.config),
    ...(checked.launcher === undefined ? {} : { launcher: checked.launcher.executable }),
  }
  if (containment(input.config) === "processcontainer") {
    // A process container sees host paths unchanged.
    const policy: Sandbox.Policy = {
      ...shared,
      containment: "processcontainer",
      mount: { host: checked.mount, guest: checked.mount },
      ui: effectiveUi(input.config.ui),
    }
    return { policy, problems: checked.problems }
  }
  const guest = Result.try({ try: () => toGuestPath(checked.mount), catch: errorMessage })
  const policy: Sandbox.Policy = {
    ...shared,
    containment: "microvm",
    image: input.config.image ?? DEFAULT_IMAGE,
    mount: { host: checked.mount, ...(Result.isSuccess(guest) ? { guest: guest.success } : {}) },
  }
  return { policy, problems: [...checked.problems, ...(Result.isFailure(guest) ? [guest.failure] : [])] }
}

// Checks that fail every command before launch. The spawner reports the first; `inspect` reports them all.
function preflight(config: ConfigSandbox.Mxc, directory: string) {
  const active = FSUtil.resolve(directory)
  const mount = FSUtil.resolve(path.resolve(active, config.mount ?? "."))
  const launcher = Result.try({ try: findLauncher, catch: errorMessage })
  return {
    mount,
    launcher: Result.getOrUndefined(launcher),
    problems: [
      ...(FSUtil.contains(mount, active)
        ? []
        : [`MXC mount must contain the active directory: ${mount} does not contain ${active}`]),
      ...containmentProblems(config),
      ...(Result.isFailure(launcher) ? [launcher.failure] : []),
    ],
  }
}

// Like MXC itself, settings the selected containment cannot apply fail commands rather than being ignored.
function containmentProblems(config: ConfigSandbox.Mxc) {
  if (containment(config) === "microvm")
    return [
      ...(config.image?.trim() === "" ? ["experimental.sandbox.image must not be blank"] : []),
      ...(config.ui === undefined ? [] : ["experimental.sandbox.ui applies only to processcontainer containment"]),
    ]
  const host = shell(config)
  return [
    ...(config.image === undefined ? [] : ["experimental.sandbox.image applies only to microvm containment"]),
    ...(path.isAbsolute(host) && fs.existsSync(host) ? [] : [`MXC processcontainer shell not found: ${host}`]),
  ]
}

function errorMessage(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause)
}

/**
 * Locates `wxc-exec` and the NVX runtime a microVM needs. `MXC_BIN_DIR` selects another MXC build, for example an MXC
 * release beside a compiled opencode, which cannot load packages: `wxc-exec` is in its `<arch>` directory and finds
 * the runtime beside itself. Otherwise both come from the installed `@microsoft/mxc-sdk` packages.
 */
function findLauncher() {
  const name = process.platform === "win32" ? "wxc-exec.exe" : "wxc-exec"
  const arch = process.arch === "arm64" ? "arm64" : "x64"
  const override = process.env.MXC_BIN_DIR
  if (override) {
    const executable = path.join(override, arch, name)
    if (fs.existsSync(executable)) return { executable }
    throw new Error(`MXC_BIN_DIR is set but ${executable} does not exist`)
  }
  const require = createRequire(import.meta.url)
  const sdk = Result.try({ try: () => require.resolve("@microsoft/mxc-sdk/package.json"), catch: errorMessage })
  if (Result.isFailure(sdk))
    throw new Error("MXC was not found. Install @microsoft/mxc-sdk, or set MXC_BIN_DIR to an MXC release.")
  const executable = path.join(path.dirname(sdk.success), "bin", arch, name)
  if (!fs.existsSync(executable)) throw new Error(`wxc-exec executable not found at ${executable}`)
  // A runtime the user points `wxc-exec` at wins. The runtime package installs only on Windows x64, the only host that
  // runs microVMs; elsewhere MXC itself reports that the host cannot run them.
  if (process.env[NVX_RUNTIME_VARIABLE]) return { executable }
  const runtime = Result.try({ try: () => require.resolve(`${NVX_RUNTIME}/package.json`), catch: errorMessage })
  if (Result.isFailure(runtime)) return { executable }
  return { executable, runtime: path.join(path.dirname(runtime.success), "aci-edge-sandboxes") }
}

/** Maps an absolute host path to its MXC guest path. Host paths are mapped 1:1 on POSIX hosts. */
function toGuestPath(hostPath: string): string {
  if (process.platform !== "win32") return hostPath
  const match = /^([A-Za-z]):[\\/](.*)$/.exec(hostPath)
  if (!match) throw new Error(`MXC requires an absolute drive path on Windows: ${hostPath}`)
  const [, drive, rest] = match
  const posixRest = rest
    .split(/[\\/]+/)
    .filter(Boolean)
    .join("/")
  return `/mnt/${drive!.toLowerCase()}${posixRest ? `/${posixRest}` : ""}`
}

function shellQuote(value: string): string {
  if (value === "") return "''"
  if (/^[A-Za-z0-9_\-.,:/@%+=]+$/.test(value)) return value
  return `'${value.replaceAll("'", `'\\''`)}'`
}

// The request carries plain strings, so Redacted arguments and environment values are revealed here.
const unwrap = (value: string | Redacted.Redacted<string>) =>
  Redacted.isRedacted(value) ? Redacted.value(value) : value

// Quotes one argument so that CommandLineToArgvW and the C runtime parse it back unchanged, as a host spawn would.
function windowsQuote(value: string): string {
  if (value !== "" && !/[\s"]/.test(value)) return value
  return `"${value.replace(/(\\*)"/g, '$1$1\\"').replace(/(\\+)$/, "$1$1")}"`
}

// MXC runs a microVM's `commandLine` with the guest's POSIX shell and has no argv mode. Literal argv (a falsy `shell`)
// is quoted into a command line that reproduces it. With a `shell`, `command` is already a complete command line, as in
// Node's `shell` option, and a shell other than the guest's default gets it as its `-c` argument.
function posixCommandLine(command: ChildProcess.StandardCommand) {
  const shell = command.options.shell
  if (shell === undefined || shell === false)
    return [command.command, ...command.args.map(unwrap)].map(shellQuote).join(" ")
  if (shell === true || shell === DEFAULT_GUEST_SHELL) return command.command
  return [shell, "-c", command.command].map(shellQuote).join(" ")
}

// A process container hands `commandLine` to CreateProcessW, so the shell and its arguments (the same ones a host spawn
// of that shell uses) are quoted into one Windows command line. cmd.exe does not parse its command line by those rules:
// with `/s /c` it runs the text between the outer quotes verbatim instead.
function windowsCommandLine(command: ChildProcess.StandardCommand, fallback: string) {
  if (command.options.shell === undefined || command.options.shell === false)
    return [command.command, ...command.args.map(unwrap)].map(windowsQuote).join(" ")
  const host = typeof command.options.shell === "string" ? command.options.shell : fallback
  if (ShellSelect.name(host) === "cmd") return `${windowsQuote(host)} /d /s /c "${command.command}"`
  return [host, ...ShellSelect.args(host, command.command)].map(windowsQuote).join(" ")
}

function buildEnv(config: ConfigSandbox.Mxc, command: ChildProcess.StandardCommand): string[] {
  const source =
    command.options.extendEnv === false ? (command.options.env ?? {}) : { ...process.env, ...command.options.env }
  const entries = Object.entries({
    ...Object.fromEntries(
      [...AGENT_ENV, ...(config.pass_env ?? [])].flatMap((key) => {
        // Windows names are case-insensitive, and runtimes disagree on the casing they report (`PATH` or `Path`).
        const value =
          process.platform === "win32"
            ? Object.entries(source).findLast(([name]) => name.toUpperCase() === key.toUpperCase())?.[1]
            : source[key]
        return value === undefined ? [] : [[key, unwrap(value)]]
      }),
    ),
    ...config.environment,
  })
  return entries.map(([key, value]) => {
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(key)) throw new Error(`Invalid MXC environment variable name: ${key}`)
    if (value.includes("\0")) throw new Error(`MXC environment variable contains NUL: ${key}`)
    return `${key}=${value}`
  })
}

function buildNetworkRule(rule: ConfigSandbox.NetworkRule): NetworkRuleWire {
  return {
    ...(rule.to
      ? { to: rule.to.map((peer) => ({ cidr: peer.cidr, ...(peer.except ? { except: peer.except } : {}) })) }
      : {}),
    ...(rule.ports
      ? {
          ports: rule.ports.map((port) => ({
            ...(port.port !== undefined ? { port: port.port } : {}),
            ...(port.end_port !== undefined ? { endPort: port.end_port } : {}),
            ...(port.protocol ? { protocol: port.protocol } : {}),
          })),
        }
      : {}),
  }
}

// Sandboxed commands have no network access unless configured.
function effectiveNetwork(config: ConfigSandbox.Mxc): Sandbox.Network {
  return {
    egress: {
      default: config.network?.egress?.default ?? "deny",
      allow: config.network?.egress?.allow ?? [],
      deny: config.network?.egress?.deny ?? [],
    },
    ingress: {
      default: config.network?.ingress?.default ?? "deny",
      host_loopback: config.network?.ingress?.host_loopback ?? "deny",
    },
  }
}

// MXC denies all window (win32k) access by default, and PowerShell, git and most other tools then fail to start. Window
// access is allowed unless configured otherwise, while the clipboard and synthetic input stay blocked.
function effectiveUi(config: ConfigSandbox.Ui | undefined): Sandbox.Ui {
  return {
    disable: config?.disable ?? false,
    clipboard: config?.clipboard ?? "none",
    injection: config?.injection ?? false,
  }
}

function buildNetwork(config: ConfigSandbox.Mxc): PolicyWire["network"] {
  const network = effectiveNetwork(config)
  return {
    egress: {
      default: network.egress.default,
      ...(config.network?.egress?.allow ? { allow: config.network.egress.allow.map(buildNetworkRule) } : {}),
      ...(config.network?.egress?.deny ? { deny: config.network.egress.deny.map(buildNetworkRule) } : {}),
    },
    ingress: {
      default: network.ingress.default,
      hostLoopback: network.ingress.host_loopback,
    },
  }
}

function buildRequest(input: {
  readonly command: ChildProcess.StandardCommand
  readonly config: ConfigSandbox.Mxc
  readonly mount: string
  readonly cwd: string
}): RequestWire {
  if (input.command.command.trim() === "") throw new Error("MXC command line must not be empty")
  const env = buildEnv(input.config, input.command)
  const environment = env.length ? ({ env, inheritDefaultEnv: true } as const) : {}
  const policy = {
    filesystem: {
      readwritePaths: [input.mount],
      ...(input.config.readonly_paths?.length ? { readonlyPaths: input.config.readonly_paths } : {}),
      ...(input.config.denied_paths?.length ? { deniedPaths: input.config.denied_paths } : {}),
    },
    network: buildNetwork(input.config),
    lifecycle: { destroyOnExit: true, preservePolicy: false },
  } as const
  if (containment(input.config) === "processcontainer")
    return {
      version: "1.0.0",
      containment: "processcontainer",
      process: {
        commandLine: windowsCommandLine(input.command, shell(input.config)),
        cwd: input.cwd,
        ...environment,
        timeout: 0,
      },
      ...policy,
      ui: effectiveUi(input.config.ui),
    }
  return {
    version: "1.1.0-alpha",
    containment: "microvm",
    microvm: { image: input.config.image ?? DEFAULT_IMAGE },
    process: {
      commandLine: posixCommandLine(input.command),
      cwd: toGuestPath(input.cwd),
      ...environment,
      timeout: WIRE_TIMEOUT_MS,
    },
    ...policy,
  }
}

function spawnError(method: string, description?: string, cause?: unknown) {
  return systemError({ _tag: "Unknown", module: "MxcSandbox", method, description, cause })
}

import {
  isConflictError,
  isForbiddenError,
  isInvalidRequestError,
  isMachineNotFoundError,
  isServiceUnavailableError,
  OpenCode,
  type MachineInfo,
  type MachineInvite,
  type MachineStatus,
  type MachineUpdateResult,
} from "@opencode/client/promise"
import { Service } from "@opencode/client/effect/service"
import { MACHINE_LINK_PATH } from "@opencode/protocol/groups/machine"
import type { Machine } from "@opencode/schema/machine"
import { Effect, Option } from "effect"
import { EOL } from "node:os"
import { Server, Standalone } from "../../commands"
import { ServerConnection } from "../../../services/server-connection"
import { ServiceConfig } from "../../../services/service-config"
import { isLoopback } from "../../../services/service-urls"
import { errorMessage } from "../../../util/error"

export const ensureMachineClient = Effect.fn("cli.machine.client")(function* () {
  const standalone = yield* Effect.serviceOption(Standalone)
  if (Option.getOrElse(standalone, () => false))
    return yield* Effect.fail(
      new Error("--standalone starts a server for this command only; a machine needs one that keeps running."),
    )
  const serverFlag = yield* Effect.serviceOption(Server).pipe(Effect.map(Option.flatten))
  if (Option.isNone(serverFlag) && (yield* ServiceConfig.read()).disabled === true)
    return yield* Effect.fail(
      new Error("Managing machines requires the background service; run `opencode service unset disabled` first."),
    )
  const server = yield* ServerConnection.resolve()
  return OpenCode.make({ baseUrl: server.endpoint.url, headers: Service.headers(server.endpoint) })
})

export function machineReach(urls: ReadonlyArray<string>): Array<Machine.Reach> {
  const parsed = urls.map((raw) => {
    const url = new URL(MACHINE_LINK_PATH, raw)
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:"
    return { href: url.href, loopback: isLoopback(url.hostname) }
  })
  const ordered = [...parsed.filter((entry) => !entry.loopback), ...parsed.filter((entry) => entry.loopback)]
  return [...new Set(ordered.map((entry) => entry.href))].map((url) => ({ type: "url" as const, url }))
}

export function formatMachineAdd(input: {
  readonly name: string
  readonly join: string
  readonly expires: number
  readonly reach: MachineInvite["reach"]
  readonly tty: boolean
  readonly now?: number
}) {
  if (!input.tty) return input.join + EOL
  const addresses = input.reach.length
    ? input.reach.map((entry) => `  ${entry.type === "iroh" ? "iroh" : entry.url}`)
    : ["  (none)"]
  const access = input.reach.some((entry) => entry.type === "iroh")
    ? "Works from any network."
    : input.reach.some((entry) => entry.type === "url" && !isLoopback(new URL(entry.url).hostname))
      ? "Works from computers that can reach one of these addresses."
      : "Only works on this computer. Pass --url with an address other computers can reach."
  return (
    [
      `Machine: ${input.name}`,
      formatExpiry(input.expires, input.now),
      "",
      input.join,
      "",
      access,
      "Addresses:",
      ...addresses,
    ].join(EOL) + EOL
  )
}

export function formatMachineList(machines: ReadonlyArray<MachineInfo>) {
  if (machines.length === 0) return "No machines added."
  const nameWidth = Math.max(...machines.map((machine) => machine.id.length))
  const statusWidth = Math.max(...machines.map((machine) => machine.status.type.length))
  return machines
    .map((machine) => {
      const details = formatMachineDetails(machine.status)
      if (!details) return `${machine.id.padEnd(nameWidth)}  ${machine.status.type}`
      return `${machine.id.padEnd(nameWidth)}  ${machine.status.type.padEnd(statusWidth)}  ${details}`
    })
    .join(EOL)
}

export function formatMachineDetails(status: MachineStatus) {
  if (status.type === "online") {
    const connection = status.connection
    const route = connection?.type === "iroh" ? connection.route : undefined
    const carrier = connection
      ? [connection.type, route?.path, route && `${Math.round(route.rtt)}ms`].filter((part) => part).join(" ")
      : undefined
    return [`${status.os}/${status.arch}`, status.version ? `v${status.version}` : undefined, carrier]
      .filter((part) => part !== undefined)
      .join("  ")
  }
  if (status.type !== "incompatible") return undefined
  const reason = status.reason
  if (reason.type === "protocol-error")
    return "worker sent a first message this server can't read; update opencode-worker on that machine"
  const update =
    reason.worker < reason.server ? "update opencode-worker on that machine" : "update OpenCode on this server"
  return `worker speaks protocol ${reason.worker}, this server needs ${reason.server}; ${update}`
}

export function formatMachineError(error: unknown, name?: string) {
  if (isForbiddenError(error)) {
    return "Machines are experimental and disabled on this server. Turn them on with OPENCODE_FLAGS=machines or experimental.machines: true in your config."
  }
  if (isInvalidRequestError(error) && error.kind === "invalid_name") {
    const label = name === undefined ? "That name" : JSON.stringify(name)
    return `${label} is not a valid machine name. Use lowercase letters, digits, and hyphens, starting with a letter, 2 to 63 characters, and not "local".`
  }
  if (isMachineNotFoundError(error)) return `No machine named ${JSON.stringify(name ?? error.machine)}.`
  if (isConflictError(error)) {
    const target = name ?? error.resource
    const label = target === undefined ? "This machine" : `Machine ${JSON.stringify(target)}`
    return `${label} is already paired. Pass --replace to issue a new join string; once the new computer joins, the computer currently paired stops being able to connect.`
  }
  return errorMessage(error)
}

export function formatMachineUpdate(result: MachineUpdateResult) {
  switch (result.state) {
    case "up-to-date":
      return `${result.machine} already runs worker ${result.version}.`
    case "downloading":
      return `${result.machine} is downloading worker ${result.version}.`
    case "draining":
      return `${result.machine} has worker ${result.version} ready and restarts once ${plural(result.runningProcesses ?? 0, "running command")} and ${plural(result.activeForwards ?? 0, "port forward")} finish.`
    case "restarting":
      return `${result.machine} is restarting on worker ${result.version}.`
  }
}

/** The server words refusals, offline machines and invalid versions itself; the rest read as any machine error. */
export function formatMachineUpdateError(error: unknown, name?: string) {
  if (isConflictError(error) || isServiceUnavailableError(error)) return error.message
  if (isInvalidRequestError(error) && error.kind === "invalid_version") return error.message
  return formatMachineError(error, name)
}

export function reportMachineError(error: unknown, name?: string) {
  return Effect.sync(() => {
    process.stderr.write(formatMachineError(error, name) + EOL)
    process.exitCode = 1
  })
}

function plural(count: number, noun: string) {
  return `${count} ${noun}${count === 1 ? "" : "s"}`
}

function formatExpiry(expires: number, now = Date.now()) {
  const remaining = Math.max(0, expires - now)
  const minutes = Math.round(remaining / 60_000)
  const at = new Date(expires).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
  if (minutes === 0) return `Expires in less than a minute (at ${at}).`
  return `Expires in ${minutes} ${minutes === 1 ? "minute" : "minutes"} (at ${at}).`
}

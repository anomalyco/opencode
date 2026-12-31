import { Duration, Effect, Option } from "effect"
import { EOL } from "node:os"
import { Commands } from "../../commands"
import { Runtime } from "../../../framework/runtime"
import {
  deviceRoleLabel,
  ensureDeviceClient,
  formatDeviceStatusDetails,
  formatDeviceUpdate,
  formatDeviceUpdateError,
  reportDeviceError,
  type DeviceClient,
  type DeviceInfo,
  type DeviceStatus,
  type DeviceUpdateResult,
} from "./common"

/** How many workers `--all` asks at once. */
const CONCURRENCY = 4

/** How `--wait` polls the device list: every two seconds, for at most 90. */
const DEVICE_UPDATE_WAIT = { interval: Duration.seconds(2), attempts: 45 }

export type DeviceUpdateInput = Runtime.Input<typeof Commands.commands.device.commands.update>

/** The part of the client `device update` uses. */
export type DeviceUpdateClient = Pick<DeviceClient, "list" | "update">

export interface DeviceUpdateOutput {
  readonly stdout: (line: string) => void
  readonly stderr: (line: string) => void
}

/**
 * Asks each targeted worker to update, prints each answer, and with `--wait` polls the device list until every worker
 * that is not already up to date is online on its new version. Returns whether any of them failed.
 */
export const runDeviceUpdate = Effect.fn("cli.device.update.run")(function* (
  client: DeviceUpdateClient,
  input: DeviceUpdateInput,
  output: DeviceUpdateOutput,
  wait = DEVICE_UPDATE_WAIT,
) {
  const targets = yield* select(client, input, output)
  const results = yield* Effect.forEach(
    targets,
    (name) =>
      Effect.tryPromise({
        try: (signal) =>
          client.update(
            {
              name,
              ...(Option.isSome(input.to) ? { version: input.to.value } : {}),
              mode: input.force ? "force" : "drain",
            },
            { signal },
          ),
        catch: (cause) => cause,
      }).pipe(
        Effect.tap((result) => Effect.sync(() => output.stdout(formatDeviceUpdate(result)))),
        Effect.map(Option.some),
        Effect.catch((error) =>
          Effect.sync(() => {
            output.stderr(formatDeviceUpdateError(error, name))
            return Option.none<DeviceUpdateResult>()
          }),
        ),
      ),
    { concurrency: CONCURRENCY },
  )
  const updated = results.flatMap((result) => (Option.isSome(result) ? [result.value] : []))
  const failed = updated.length < targets.length
  if (!input.wait) return failed
  const pending = new Map(
    updated.filter((result) => result.state !== "up-to-date").map((result) => [result.device, result.version]),
  )
  return (yield* reconnect(client, pending, output, wait)) || failed
})

const handler = Effect.fn("cli.device.update")(function* (input: DeviceUpdateInput) {
  const client = yield* ensureDeviceClient()
  const failed = yield* runDeviceUpdate(client, input, {
    stdout: (line) => process.stdout.write(line + EOL),
    stderr: (line) => process.stderr.write(line + EOL),
  })
  if (failed) process.exitCode = 1
})

export default Runtime.handler(Commands.commands.device.commands.update, (input) =>
  handler(input).pipe(Effect.catch((error) => reportDeviceError(error, Option.getOrUndefined(input.name)))),
)

/** The workers to update: the one named, or with `--all` every online worker, noting each one left out and why. */
const select = Effect.fnUntraced(function* (
  client: DeviceUpdateClient,
  input: DeviceUpdateInput,
  output: DeviceUpdateOutput,
) {
  if (Option.isSome(input.name) && input.all)
    return yield* Effect.fail(new Error("Pass a device name or --all, not both."))
  if (Option.isSome(input.name)) return [input.name.value]
  if (!input.all) return yield* Effect.fail(new Error("Pass a device name, or --all to update every online worker."))
  const devices = yield* Effect.tryPromise({
    try: (signal) => client.list({ signal }),
    catch: (cause) => cause,
  })
  const workers = devices.filter((device) => deviceRoleLabel(device) === "worker")
  workers
    .filter((worker) => worker.status?.type !== "online")
    .forEach((worker) => output.stdout(`Skipping ${worker.id}: ${skipReason(worker.status)}.`))
  const online = workers.filter((worker) => worker.status?.type === "online").map((worker) => worker.id)
  if (online.length === 0) output.stdout("No online workers to update.")
  return online
})

function skipReason(status: DeviceStatus | undefined) {
  if (!status) return "offline"
  if (status.type === "incompatible") return `incompatible, ${formatDeviceStatusDetails(status)}`
  return status.type
}

/**
 * Polls until each pending worker is online on its version, or came back incompatible. Returns whether any worker
 * came back incompatible or did not come back within the attempts.
 */
const reconnect = Effect.fnUntraced(function* (
  client: DeviceUpdateClient,
  pending: Map<string, string>,
  output: DeviceUpdateOutput,
  wait: typeof DEVICE_UPDATE_WAIT,
) {
  const refused = new Set<string>()
  const last = new Map<string, DeviceStatus | undefined>()
  for (let attempt = 0; attempt < wait.attempts && pending.size > 0; attempt++) {
    if (attempt > 0) yield* Effect.sleep(wait.interval)
    const devices = yield* Effect.tryPromise({
      try: (signal) => client.list({ signal }),
      catch: (cause) => cause,
    })
    devices
      .filter((device) => pending.has(device.id))
      .forEach((device: DeviceInfo) => {
        const version = pending.get(device.id)
        last.set(device.id, device.status)
        if (device.status?.type === "online" && device.status.version === version) {
          output.stdout(`${device.id} is online on worker ${version}.`)
          pending.delete(device.id)
          return
        }
        if (device.status?.type !== "incompatible") return
        output.stderr(`${device.id} came back incompatible: ${formatDeviceStatusDetails(device.status)}.`)
        refused.add(device.id)
        pending.delete(device.id)
      })
  }
  const seconds = Math.round(Duration.toSeconds(wait.interval) * wait.attempts)
  pending.forEach((version, name) =>
    output.stderr(
      `Timed out after ${seconds}s waiting for ${name} to come back on worker ${version}${describeNow(last.get(name))}.`,
    ),
  )
  return refused.size > 0 || pending.size > 0
})

function describeNow(status: DeviceStatus | undefined) {
  if (!status) return ""
  if (status.type === "online") return status.version ? `; it runs ${status.version}` : "; it is online"
  return `; it is ${status.type}`
}

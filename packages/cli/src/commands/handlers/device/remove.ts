import { cancel, confirm, isCancel, log } from "@clack/prompts"
import { Effect } from "effect"
import { EOL } from "node:os"
import { Commands } from "../../commands"
import { Runtime } from "../../../framework/runtime"
import {
  deviceDisplayName,
  ensureDeviceClient,
  isWorkerDevice,
  plural,
  reportDeviceError,
  type DeviceClient,
  type DeviceInfo,
} from "./common"

export interface RemoveConfirmPrompt {
  readonly interactive: () => boolean
  readonly warn: (message: string) => void
  readonly info: (message: string) => void
  readonly cancel: (message: string) => void
  readonly confirm: (message: string) => Promise<boolean | symbol>
}

export interface DeviceRemoveOutput {
  readonly stdout: (line: string) => void
  readonly stderr: (line: string) => void
  readonly setExitCode: (code: number) => void
}

const terminalPrompt: RemoveConfirmPrompt = {
  interactive: () => Boolean(process.stdin.isTTY && process.stdout.isTTY),
  warn: (message) => log.warn(message),
  info: (message) => log.info(message),
  cancel: (message) => cancel(message),
  confirm: (message) => confirm({ message, initialValue: false }),
}

const defaultOutput: DeviceRemoveOutput = {
  stdout: (line) => process.stdout.write(line + EOL),
  stderr: (line) => process.stderr.write(line + EOL),
  setExitCode: (code) => {
    process.exitCode = code
  },
}

export function removalWarnings(device: DeviceInfo | undefined): Array<string> {
  if (!device) return []
  const warnings: Array<string> = []
  if (device.current) {
    warnings.push("This is the current device. Removing it will immediately disconnect this session.")
  }
  const running = device.runningProcesses ?? 0
  if (isWorkerDevice(device) && running > 0) {
    warnings.push(
      `Worker ${JSON.stringify(device.workerName ?? device.id)} has ${plural(running, "running process", "running processes")} that will be stopped immediately.`,
    )
  }
  return warnings
}

export const runDeviceRemove = Effect.fn("cli.device.remove.run")(function* (
  client: Pick<DeviceClient, "list" | "remove">,
  input: { readonly id: string; readonly yes: boolean },
  prompt: RemoveConfirmPrompt = terminalPrompt,
  output: DeviceRemoveOutput = defaultOutput,
) {
  if (!input.yes) {
    const devices = yield* Effect.tryPromise({
      try: (signal) => client.list({ signal }),
      catch: (cause) => cause,
    })
    const target = devices.find((device) => device.id === input.id || device.workerName === input.id)
    const warnings = removalWarnings(target)
    if (!prompt.interactive()) {
      for (const warning of warnings) output.stderr(warning)
      output.stderr(`Removing device ${JSON.stringify(input.id)} requires confirmation. Run interactively or pass --yes.`)
      output.setExitCode(1)
      return false
    }
    for (const warning of warnings) prompt.warn(warning)
    const label = target ? `${deviceDisplayName(target)} (${target.id})` : input.id
    const accepted = yield* Effect.promise(() => prompt.confirm(`Remove device ${label}?`))
    if (isCancel(accepted) || typeof accepted === "symbol") {
      prompt.cancel("Device was not removed.")
      output.setExitCode(130)
      return false
    }
    if (accepted !== true) {
      prompt.info("Device was not removed.")
      return false
    }
  }
  yield* Effect.tryPromise({
    try: (signal) => client.remove({ id: input.id }, { signal }),
    catch: (cause) => cause,
  })
  output.stdout(`Removed device ${input.id}.`)
  return true
})

const handler = Effect.fn("cli.device.remove")(function* (
  input: Runtime.Input<typeof Commands.commands.link.commands.remove>,
) {
  const client = yield* ensureDeviceClient()
  yield* runDeviceRemove(client, input)
})

export default Runtime.handler(Commands.commands.link.commands.remove, (input) =>
  handler(input).pipe(Effect.catch((error) => reportDeviceError(error, input.id))),
)

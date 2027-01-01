export * as AutomationSsh from "./ssh.js"

import type { Automation } from "@opencode/schema/automation"
import { Effect } from "effect"
import { AppProcess } from "@opencode/util/process"
import { Credential } from "../credential.js"
import { Plugin } from "../plugin/service.js"
import type { SessionSchema } from "../session/schema.js"
import { Shell } from "../shell.js"
import { ShellSelect } from "../shell/select.js"
import { type Invocation } from "./author.js"
import { AutomationShell } from "./shell.js"

const quote = (value: string, program: string) => {
  if (ShellSelect.ps(program)) return `'${value.replaceAll("'", "''")}'`
  if (ShellSelect.name(program) === "cmd") return `"${value.replaceAll('"', '\\"')}"`
  return `'${value.replaceAll("'", "'\\''")}'`
}

/** Builds a fixed command without putting the secret value in the shell command or its persisted metadata. */
export const command = (action: Automation.SshAction, program: string) => {
  const ssh = [
    "ssh",
    "-T",
    "-o",
    "StrictHostKeyChecking=accept-new",
    ...(action.secret === undefined ? ["-o", "BatchMode=yes"] : ["-o", "NumberOfPasswordPrompts=1"]),
    "--",
    quote(action.target, program),
    quote(action.command, program),
  ].join(" ")
  return action.secret === undefined ? ssh : `sshpass -e ${ssh}`
}

export const authorize = Effect.fnUntraced(function* (
  owner: SessionSchema.Info,
  name: string,
  trigger: Automation.Trigger,
  action: Automation.SshAction,
  invocation?: Invocation,
) {
  const select = yield* ShellSelect.Service
  const program = yield* select.resolve({ priority: "compat" })
  return yield* AutomationShell.authorize(
    owner,
    name,
    trigger,
    { type: "shell", command: command(action, program) },
    invocation,
  )
})

export const redact = (text: string, value: string, name: string) => text.replaceAll(value, `[REDACTED:${name}]`)

export const start = Effect.fnUntraced(function* (
  owner: SessionSchema.Info,
  action: Automation.SshAction,
  directory: string,
  credentials: Credential.Interface,
) {
  yield* Plugin.awaitActivation
  const shell = yield* Shell.Service
  const select = yield* ShellSelect.Service
  const program = yield* select.resolve({ priority: "compat" })
  const secretName = action.secret
  const fixed = command(action, program)
  const secret = secretName === undefined ? undefined : yield* credentials.resolveSecret(owner.projectID, secretName)
  if (secretName !== undefined && secret === undefined)
    return yield* Effect.fail(
      new AppProcess.AppProcessError({
        command: fixed,
        cause: new Error(`Automation secret not found: ${secretName}`),
      }),
    )
  const info = yield* shell.create(
    { command: fixed, cwd: directory, shell: program, metadata: { sessionID: owner.id } },
    (input) =>
      Effect.sync(() => {
        input.command = fixed
        input.cwd = directory
        input.shell = program
        input.timeout = 0
        if (secret) input.env.SSHPASS = secret.value
      }),
  )
  return shell.result(info).pipe(
    Effect.onInterrupt(() => shell.stop(info.id, "killed").pipe(Effect.ignore)),
    Effect.flatMap((result) =>
      Effect.gen(function* () {
        if (!secret || !result.capture || secretName === undefined) return result
        result.capture.output = redact(result.capture.output, secret.value, secretName)
        const contents = yield* Effect.tryPromise(() => Bun.file(info.file).text()).pipe(
          Effect.orElseSucceed(() => undefined),
        )
        if (contents !== undefined)
          yield* Effect.promise(() => Bun.write(info.file, redact(contents, secret.value, secretName))).pipe(
            Effect.ignore,
          )
        return result
      }),
    ),
  )
})

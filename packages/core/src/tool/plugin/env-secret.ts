export * as EnvSecretTool from "./env-secret.js"

import { lstat } from "node:fs/promises"
import path from "node:path"
import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Tool } from "@opencode/schema/tool"
import { FSUtil } from "@opencode/util/fs-util"
import { AppProcess } from "@opencode/util/process"
import { Effect, Schema } from "effect"
import { ChildProcess } from "effect/process"
import { Agent } from "../../agent.js"
import { EnvSecret } from "../../env-secret.js"
import type { EnvSecretRedact } from "../../env-secret/redact.js"
import { Environment } from "../../environment/index.js"
import { FileAccess } from "../../file-access.js"
import { FileWrite } from "../../file-write.js"
import { Flag } from "../../flag.js"
import { Form } from "../../form.js"
import { Location } from "../../location.js"
import { Permission } from "../../permission.js"
import { Session } from "../../session.js"
import { ShellPermissions } from "../../shell/permissions.js"
import { ShellSelect } from "../../shell/select.js"

export const name = "request_secret"

export const description = `Ask the user for a secret (an API key, token or password) and deliver it where it belongs, without the value ever reaching you.
The user types the value into a masked prompt. OpenCode does not store it: this tool puts it at the destination you choose and tells you only where it went.
Choose the destination the way the project already handles secrets:
- dotenv: write NAME=value into a dotenv file in the project (created if missing; an existing line for NAME is replaced).
- command: run a shell command that reads the value from stdin, such as \`gh secret set NAME\`, \`wrangler secret put NAME\` or a varlock or keychain command. The user approves the command like any shell command before being asked for the value.
Values typed here are scrubbed from later tool output until the server restarts.`

export const Name = Schema.String.check(Schema.isMaxLength(128), Schema.isPattern(/^[A-Za-z_][A-Za-z0-9_]*$/)).annotate(
  {
    description: "The secret's name, such as STRIPE_API_KEY. A dotenv destination uses it as the key.",
  },
)

export const Destination = Schema.Union([
  Schema.Struct({
    type: Schema.Literal("dotenv"),
    file: Schema.String.annotate({
      description: "Dotenv file path relative to the project, such as .env or apps/web/.env.local",
    }),
  }),
  Schema.Struct({
    type: Schema.Literal("command"),
    command: Schema.String.annotate({
      description:
        "Shell command run in the working directory that reads the secret from stdin, such as `gh secret set STRIPE_API_KEY`",
    }),
  }),
]).annotate({ description: "Where to put the value" })
export type Destination = typeof Destination.Type

export const Input = Schema.Struct({
  name: Name,
  reason: Schema.String.annotate({
    description: "Short explanation shown to the user of why the secret is needed",
  }),
  destination: Destination,
})

export const Output = Schema.Struct({
  name: Schema.String,
  destination: Schema.String,
  gitignored: Schema.optionalKey(Schema.Boolean),
  exitCode: Schema.optionalKey(Schema.Number),
})
export type Output = typeof Output.Type

const MAX_COMMAND_OUTPUT = 16 * 1024

export const Plugin = {
  id: "opencode.tool.env-secret",
  effect: Effect.fn("EnvSecretTool.Plugin")(function* (ctx: Context) {
    const secrets = yield* EnvSecret.Service
    const forms = yield* Form.Service
    const location = yield* Location.Service
    const permission = yield* Permission.Service
    const flags = yield* Flag.Service
    const fs = yield* FSUtil.Service
    const proc = yield* AppProcess.Service
    const access = yield* FileAccess.Service
    const sessions = yield* Session.Service
    const agents = yield* Agent.Service
    const shellSelect = yield* ShellSelect.Service
    const currentWorkingDirectory = yield* Environment.workingDirectoryResolver
    const fileWrite = yield* FileWrite.Service

    yield* ctx.tool.hook("execute.after", (event) =>
      Effect.gen(function* () {
        if (!(yield* flags.enabled("env_secrets"))) return
        const redactor = yield* secrets.redactor
        if (!redactor.active) return

        if (event.status === "error") {
          const message = redactor.text(event.error.message)
          const metadata = event.error.metadata === undefined ? undefined : redactor.value(event.error.metadata)
          if (message !== event.error.message || metadata !== event.error.metadata) {
            // The cause is dropped on purpose: a defect's message or stack can hold the raw value.
            event.error = new Tool.Error({
              message,
              ...(metadata === undefined ? {} : { metadata }),
            })
          }
          return
        }

        const content = scrubContent(event.result.content, redactor)
        const output = event.result.output === undefined ? undefined : redactor.value(event.result.output)
        const metadata = event.result.metadata === undefined ? undefined : redactor.value(event.result.metadata)
        if (content !== event.result.content || output !== event.result.output || metadata !== event.result.metadata) {
          event.result = {
            ...(output === undefined ? {} : { output }),
            content,
            ...(metadata === undefined ? {} : { metadata }),
          }
        }
      }),
    )

    // Checked before the user is asked anything: the file must be inside the project, also after following symlinks,
    // and the agent needs the same `edit` permission the write tool asks for. No diff preview: it would show the value.
    // Resolves the dotenv file and refuses it outside the project, also after following symlinks (dangling ones too).
    const containedDotenv = (file: string) =>
      Effect.gen(function* () {
        const target = yield* access
          .resolve({ path: file, kind: "file" })
          .pipe(Effect.mapError((error) => new ToolFailure({ message: `Could not resolve ${file}`, error })))
        const absolute = target.absolute
        const roots = yield* Effect.forEach([location.directory, location.project.directory], (root) =>
          fs.resolve(root),
        )
        const real = path.join(yield* fs.resolve(path.dirname(absolute)), path.basename(absolute))
        const exists = yield* fs.existsSafe(absolute)
        const linked = exists ? yield* fs.resolve(absolute) : real
        const link = yield* Effect.promise(() =>
          lstat(absolute).then(
            (stat) => stat.isSymbolicLink(),
            () => false,
          ),
        )
        const inside = (candidate: string) =>
          roots.some((root) => root !== path.parse(root).root && FSUtil.contains(root, candidate) && candidate !== root)
        // A symlink whose target doesn't exist would be followed to wherever it points when the file is written.
        if (target.externalDirectory || !inside(real) || !inside(linked) || (link && !exists))
          return yield* new ToolFailure({ message: `Refusing to write a secret outside the project: ${file}` })
        return { target, link }
      })

    const prepareDotenv = (file: string, key: string, context: Tool.Context) =>
      Effect.gen(function* () {
        const checked = yield* containedDotenv(file)
        const absolute = checked.target.absolute
        yield* fileWrite
          .authorize(checked.target, context)
          .pipe(Effect.mapError((error) => new ToolFailure({ message: `Permission denied: edit ${file}`, error })))
        const label = path.relative(location.directory, absolute)
        return {
          label,
          deliver: (value: string) =>
            Effect.gen(function* () {
              // The user may answer much later: the file must still be the one that was checked and approved.
              const recheck = yield* containedDotenv(file)
              if (recheck.target.absolute !== absolute || recheck.link !== checked.link)
                return yield* new ToolFailure({
                  message: `Refusing to write a secret: ${file} changed while the user was asked; nothing was saved.`,
                })
              const existing = yield* fs.readFileStringSafe(absolute)
              yield* fs.writeWithDirs(
                absolute,
                upsertDotenv(existing ?? "", key, value),
                existing === undefined ? 0o600 : undefined,
              )
              const ignored = yield* proc.run(
                ChildProcess.make("git", ["check-ignore", "--quiet", "--no-index", "--", absolute], {
                  cwd: path.dirname(absolute),
                  extendEnv: true,
                }),
              )
              // 0: ignored, 1: not ignored, anything else (such as 128 outside a repository): nothing to commit it to.
              const gitignored = ignored.exitCode !== 1
              const output: Output = {
                name: key,
                destination: label,
                gitignored,
              }
              return {
                output,
                content: [
                  `Saved to ${label} as ${key}.`,
                  ...(gitignored ? [] : [`${label} is not gitignored, so the secret could be committed.`]),
                ].join(" "),
                metadata: {
                  name: key,
                  destination: label,
                  type: "dotenv",
                  gitignored,
                },
              }
            }).pipe(
              Effect.mapError(
                (error) =>
                  new ToolFailure({
                    message: `Could not write ${label}: ${error.message}`,
                  }),
              ),
            ),
        }
      })

    // The user approves the command through the same permission requests the shell tool makes, before being asked.
    const prepareCommand = (command: string, name: string, context: Tool.Context) =>
      Effect.gen(function* () {
        const workingDirectory = yield* currentWorkingDirectory
        const target = yield* access.resolve({
          path: workingDirectory.absolute,
          base: workingDirectory,
          kind: "directory",
        })
        const shell = yield* shellSelect.resolve({ priority: "compat" })
        const requests = yield* ShellPermissions.requests(access, {
          command,
          program: shell,
          target,
          policy: Effect.gen(function* () {
            const session = yield* sessions.get(context.sessionID)
            const agent = yield* agents.resolve(context.agent)
            return Permission.Policy.fromRules(agent?.permissions ?? [], session.permissions ?? [])
          }),
        })
        yield* Effect.forEach(
          requests,
          (request) =>
            permission.assert({
              ...request,
              ...Permission.invocation(context),
            }),
          { discard: true },
        )
        return {
          label: command,
          deliver: (value: string) =>
            Effect.gen(function* () {
              const result = yield* proc
                .run(
                  ChildProcess.make(shell, ShellSelect.args(shell, command), {
                    cwd: target.absolute,
                    extendEnv: true,
                  }),
                  {
                    stdin: value,
                    combineOutput: true,
                    maxOutputBytes: MAX_COMMAND_OUTPUT,
                  },
                )
                .pipe(
                  Effect.mapError(
                    (error) =>
                      new ToolFailure({
                        message: `Could not run ${command}`,
                        error,
                      }),
                  ),
                )
              const redactor = yield* secrets.redactor
              const shown = redactor.text((result.output ?? result.stdout).toString("utf8")).trim()
              const content = [
                `Sent ${name} to \`${command}\` on stdin. Exit code ${result.exitCode}.`,
                ...(shown ? [shown] : []),
              ].join("\n\n")
              const metadata = {
                name,
                destination: command,
                type: "command",
                exitCode: result.exitCode,
              }
              if (result.exitCode !== 0) return yield* new ToolFailure({ message: content, metadata })
              const output: Output = {
                name,
                destination: command,
                exitCode: result.exitCode,
              }
              return { output, content, metadata }
            }),
        }
      }).pipe(
        Effect.mapError(
          (error) =>
            new ToolFailure({
              message: `Permission denied: ${command}`,
              error,
            }),
        ),
      )

    yield* ctx.tool
      .transform((editor) => {
        if (!flags.current().env_secrets.enabled) return
        editor.add({
          name,
          options: { codemode: false },
          description,
          input: Input,
          output: Output,
          execute: (input, context) =>
            Effect.gen(function* () {
              yield* permission
                .assert({
                  action: name,
                  resources: [input.name],
                  save: ["*"],
                  ...Permission.invocation(context),
                })
                .pipe(
                  Effect.mapError(
                    (error) =>
                      new ToolFailure({
                        message: `Permission denied: ${name}`,
                        error,
                      }),
                  ),
                )
              const destination =
                input.destination.type === "dotenv"
                  ? yield* prepareDotenv(input.destination.file, input.name, context)
                  : yield* prepareCommand(input.destination.command, input.name, context)
              const value = yield* askValue(forms, context, {
                name: input.name,
                reason: input.reason,
                destination: {
                  type: input.destination.type,
                  label: destination.label,
                },
              })
              // Remembered before delivery, so a command that echoes the value is already scrubbed.
              yield* secrets.remember(input.name, value, location.project.id)
              return yield* destination.deliver(value)
            }),
        })
      })
      .pipe(Effect.orDie)
  }),
}

/** Asks the user for the value. The answer goes only to this tool: never into events, form state or the result. */
const askValue = Effect.fnUntraced(function* (
  forms: Form.Interface,
  context: Tool.Context,
  request: {
    readonly name: string
    readonly reason: string
    readonly destination: {
      readonly type: Destination["type"]
      readonly label: string
    }
  },
) {
  const state = yield* forms
    .ask({
      sessionID: context.sessionID,
      title: `Provide ${request.name}`,
      metadata: {
        kind: "env-secret",
        name: request.name,
        reason: request.reason,
        destination: request.destination,
        tool: { messageID: context.messageID, id: context.id },
      },
      fields: [
        {
          key: "value",
          title: request.name,
          description: [request.reason, `It will be saved to ${request.destination.label}.`].join("\n\n"),
          type: "string",
          required: true,
          experimental: { sensitive: true },
        },
      ],
    })
    .pipe(Effect.orDie)

  if (state.status === "cancelled")
    return yield* new ToolFailure({
      message: state.message ?? `The user dismissed the request for ${request.name}; nothing was saved.`,
      metadata: { name: request.name, cancelled: true },
    })
  const value = state.answer.value
  if (typeof value !== "string" || value.length === 0)
    return yield* new ToolFailure({
      message: `No value was entered for ${request.name}; nothing was saved.`,
    })
  return value
})

/** Sets `key` in dotenv text: every existing line for it is replaced, other lines are left alone. */
export function upsertDotenv(text: string, key: string, value: string) {
  const line = `${key}=${quoteDotenv(value)}`
  const pattern = new RegExp(`^(\\s*(?:export\\s+)?)${key}\\s*=.*$`)
  const lines = text.length === 0 ? [] : text.split(/\r?\n/)
  const replaced = lines.map((item) => {
    const match = pattern.exec(item)
    return match ? `${match[1]}${line}` : item
  })
  if (replaced.some((item, index) => item !== lines[index])) return replaced.join("\n")
  const body = text.length === 0 || text.endsWith("\n") ? text : `${text}\n`
  return `${body}${line}\n`
}

function quoteDotenv(value: string) {
  if (/^[A-Za-z0-9_\-.\/:@+,]*$/.test(value)) return value
  if (!/['\r\n]/.test(value)) return `'${value}'`
  return `"${value.replace(/\\/g, "\\\\").replace(/"/g, '\\"').replace(/\r?\n/g, "\\n")}"`
}

function scrubContent(content: Tool.Result["content"], redactor: EnvSecretRedact.Redactor): Tool.Result["content"] {
  if (typeof content === "string") return redactor.text(content)
  if (content === undefined) return undefined
  let changed = false
  const next = content.map((item) => {
    if (item.type !== "text") return item
    const text = redactor.text(item.text)
    if (text === item.text) return item
    changed = true
    return { ...item, text }
  })
  return changed ? next : content
}

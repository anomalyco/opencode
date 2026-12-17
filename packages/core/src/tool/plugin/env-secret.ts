export * as EnvSecretTool from "./env-secret.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Tool } from "@opencode/schema/tool"
import { Effect, Schema } from "effect"
import { EnvSecret } from "../../env-secret.js"
import type { EnvSecretRedact } from "../../env-secret/redact.js"
import { Flag } from "../../flag.js"
import { Form } from "../../form.js"
import { Location } from "../../location.js"
import { Permission } from "../../permission.js"

export const name = "request_secret"

export const description = `Request a named environment secret (such as an API key) from the user via a masked, write-only UI prompt.
Use this tool when a command or task requires an environment variable secret (e.g. ELEVENLABS_API_KEY) that is not currently configured.
The user enters the secret directly into OpenCode's local secret store; this tool returns only confirmation that it is set and injected into shell commands (outputs are best-effort scrubbed).`

export const Input = Schema.Struct({
  name: EnvSecret.Name.annotate({
    description: "Environment variable name to request (uppercase POSIX identifier, e.g. ELEVENLABS_API_KEY)",
  }),
  reason: Schema.optionalKey(Schema.String).annotate({
    description: "Short explanation shown to the user describing why this secret is needed",
  }),
  scope: Schema.optionalKey(EnvSecret.Scope).annotate({
    description: "Suggested scope for storing the secret: project (default) or global",
  }),
})

export const Output = Schema.Struct({
  name: EnvSecret.Name,
  status: Schema.Literals(["already_set", "set"]),
  scope: EnvSecret.Scope,
})
export type Output = typeof Output.Type

export const Plugin = {
  id: "opencode.tool.env-secret",
  effect: Effect.fn("EnvSecretTool.Plugin")(function* (ctx: Context) {
    const secrets = yield* EnvSecret.Service
    const forms = yield* Form.Service
    const location = yield* Location.Service
    const permission = yield* Permission.Service
    const flags = yield* Flag.Service

    yield* ctx.shell.hook("create.before", (invocation) =>
      Effect.gen(function* () {
        if (!(yield* flags.enabled("env_secrets"))) return
        const resolved = yield* secrets.resolve(location.project.id)
        for (const [key, value] of Object.entries(resolved)) {
          invocation.env[key] = value
        }
      }),
    )

    yield* ctx.tool.hook("execute.after", (event) =>
      Effect.gen(function* () {
        if (!(yield* flags.enabled("env_secrets"))) return
        const redactor = yield* secrets.redactor(location.project.id)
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
        if (
          content !== event.result.content ||
          output !== event.result.output ||
          metadata !== event.result.metadata
        ) {
          event.result = {
            ...(output === undefined ? {} : { output }),
            content,
            ...(metadata === undefined ? {} : { metadata }),
          }
        }
      }),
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
            permission
              .assert({
                action: name,
                resources: [input.name],
                save: ["*"],
                ...Permission.invocation(context),
              })
              .pipe(
                Effect.mapError((error) => new ToolFailure({ message: `Permission denied: ${name}`, error })),
                Effect.andThen(
                  Effect.gen(function* () {
                    const existing = findEffective(
                      yield* secrets.list({ projectID: location.project.id }),
                      input.name,
                    )
                    if (existing) {
                      const output: Output = { name: existing.name, status: "already_set", scope: existing.scope }
                      return {
                        output,
                        content: `${existing.name} is already set (${existing.scope} scope) and available in shell commands.`,
                        metadata: { name: existing.name, scope: existing.scope, status: "already_set" },
                      }
                    }

                    const defaultScope: EnvSecret.Scope = input.scope ?? "project"
                    const state = yield* forms
                      .ask({
                        sessionID: context.sessionID,
                        title: `Provide ${input.name}`,
                        metadata: {
                          kind: "env-secret",
                          // Clients without the inline secret card (TUI, ACP, SDK) show this generic form instead, so
                          // it says where to add the value: secret values never travel through a form answer.
                          message: fallbackMessage(input.name, input.reason),
                          name: input.name,
                          ...(input.reason ? { reason: input.reason } : {}),
                          defaultScope,
                          projectID: location.project.id,
                          tool: { messageID: context.messageID, id: context.id },
                        },
                        fields: [
                          {
                            key: "status",
                            title: "Status",
                            description: `Choose Done once ${input.name} is added in OpenCode Secrets.`,
                            type: "string",
                            required: true,
                            custom: false,
                            options: [
                              { value: "saved", label: "Done, it is added" },
                              { value: "skipped", label: "Not now" },
                            ],
                          },
                          {
                            key: "scope",
                            title: "Scope",
                            type: "string",
                            required: false,
                            custom: false,
                            default: defaultScope,
                            options: [
                              { value: "project", label: "Project" },
                              { value: "global", label: "Global" },
                            ],
                          },
                        ],
                      })
                      .pipe(Effect.orDie)

                    if (state.status === "cancelled") {
                      return yield* new ToolFailure({
                        message:
                          state.message ?? `The secret request for ${input.name} was cancelled before a value was provided.`,
                        metadata: { name: input.name, cancelled: true },
                      })
                    }

                    if (state.answer.status === "skipped") {
                      return yield* new ToolFailure({
                        message: `The user chose not to provide ${input.name} now.`,
                        metadata: { name: input.name, skipped: true },
                      })
                    }

                    // Re-read the store to verify the secret was actually persisted via the write-only API.
                    const saved = findEffective(
                      yield* secrets.list({ projectID: location.project.id }),
                      input.name,
                    )
                    if (!saved) {
                      return yield* new ToolFailure({
                        message: `${input.name} is still not set. The user has to add it in OpenCode Secrets (the desktop app's Settings › Secrets, or /secret ${input.name} in its composer) before shell commands can use it.`,
                      })
                    }

                    const output: Output = { name: saved.name, status: "set", scope: saved.scope }
                    return {
                      output,
                      content: `${saved.name} is now set (${saved.scope} scope) and available in shell commands.`,
                      metadata: { name: saved.name, scope: saved.scope, status: "set" },
                    }
                  }),
                ),
              ),
        })
      })
      .pipe(Effect.orDie)
  }),
}

function fallbackMessage(name: EnvSecret.Name, reason: string | undefined) {
  return [
    ...(reason ? [reason] : []),
    `Add ${name} in OpenCode Secrets: in the desktop app, open Settings › Secrets or type /secret ${name} in the composer. Don't paste the value here.`,
  ].join("\n\n")
}

function findEffective(items: ReadonlyArray<EnvSecret.Summary>, target: EnvSecret.Name) {
  const project = items.find((item) => item.name === target && item.scope === "project")
  if (project) return project
  return items.find((item) => item.name === target && item.scope === "global")
}

function scrubContent(
  content: Tool.Result["content"],
  redactor: EnvSecretRedact.Redactor,
): Tool.Result["content"] {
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

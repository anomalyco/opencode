export * as SecretTool from "./secret.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { ToolFailure } from "@opencode/ai/effect"
import { Effect, Option, Schema } from "effect"
import { CodeModeTool } from "../../codemode/tool.js"
import { Form } from "../../form.js"
import { Permission } from "../../permission.js"
import { Form as FormSchema } from "@opencode/schema/form"
import { IntegrationID } from "@opencode/schema/integration-id"

export const name = "request_secret"

export const description = `Ask the user to enter an API key or other secret in a secure masked prompt. The value is stored as an integration credential and never returned to you; only a credential reference (id, label, integrationID) is returned. Use this when an integration needs a key or token that the user must provide, then refer to the credential reference instead of the secret value.`

export const Input = Schema.Struct({
  integrationID: IntegrationID.annotate({ description: "Integration the secret belongs to" }),
  title: Schema.String.pipe(Schema.optional).annotate({ description: "Short title shown on the prompt" }),
  reason: Schema.String.pipe(Schema.optional).annotate({ description: "Why the secret is needed, shown to the user" }),
  label: Schema.String.pipe(Schema.optional).annotate({ description: "Label for the stored credential" }),
})

export const Output = FormSchema.CredentialRef

const SECRET_KEY = "secret"

export const Plugin = {
  id: "opencode.tool.request_secret",
  effect: Effect.fn("SecretTool.Plugin")(function* (ctx: Context) {
    const forms = yield* Form.Service
    const permission = yield* Permission.Service

    yield* ctx.tool
      .transform((editor) =>
        editor.add({
          name,
          options: { codemode: false },
          description,
          input: Input,
          output: Output,
          execute: (input, context) =>
            permission
              .assert({
                action: "question",
                resources: ["*"],
                ...Permission.invocation(context),
              })
              .pipe(
                Effect.mapError((error) => new ToolFailure({ message: "Permission denied: request_secret", error })),
                Effect.andThen(CodeModeTool.Parent),
                Effect.andThen((parent) =>
                  forms
                    .ask({
                      sessionID: context.sessionID,
                      title: input.title?.trim() || `Add secret for ${input.integrationID}`,
                      metadata: {
                        kind: "request_secret",
                        tool: { messageID: context.messageID, id: parent ?? context.id },
                      },
                      fields: [
                        {
                          key: SECRET_KEY,
                          type: "secret",
                          title: input.title?.trim() || "Secret",
                          description: input.reason,
                          store: {
                            integrationID: input.integrationID,
                            ...(input.label === undefined ? {} : { label: input.label }),
                          },
                        },
                      ],
                    })
                    .pipe(Effect.orDie),
                ),
                Effect.flatMap((state) => {
                  if (state.status === "cancelled") {
                    return Effect.fail(
                      new ToolFailure({
                        message: state.message ?? "The user cancelled the secret request",
                      }),
                    )
                  }
                  const value = state.answer[SECRET_KEY]
                  const parsed = Schema.decodeUnknownOption(FormSchema.CredentialRef)(value)
                  if (Option.isNone(parsed)) {
                    return Effect.fail(new ToolFailure({ message: "Secret request did not return a credential reference" }))
                  }
                  const credential = parsed.value
                  return Effect.succeed({
                    output: credential,
                    content: `The user saved the secret as credential "${credential.label}" (${credential.id}) for integration ${credential.integrationID}. The secret value is not available to you; use the credential reference instead.`,
                    metadata: { credential },
                  })
                }),
              ),
        }),
      )
      .pipe(Effect.orDie)
  }),
}

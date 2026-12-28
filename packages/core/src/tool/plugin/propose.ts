export * as ProposeTool from "./propose.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { ToolFailure } from "@opencode/ai/effect"
import { Tool } from "@opencode/schema/tool"
import { Effect, Option, Schema } from "effect"
import { CodeModeTool } from "../../codemode/tool.js"
import { Flag } from "../../flag.js"
import { Form } from "../../form.js"
import { Permission } from "../../permission.js"
import { Propose } from "../../propose.js"

export const name = "propose"

export const description = `Show the user a card with data to review, edit and approve, and get the approved values back. Use it before work whose details the user should check or adjust, such as a pull request, a message or a batch of changes.

Usage notes:
- Put everything the user should judge in \`data\`, and list in \`editable\` what they may change. The rest is shown read-only.
- Act on the returned \`data\`, never on the values you proposed: the user may have changed them.
- The call fails with the user's note when they send the proposal back. Revise it and propose again.
- To ask a question with a few choices, use the question tool instead.`

const codeModeDescription = `${description}
- The script waits for the approval, so do the approved work right after it in the same script: \`const { data } = await tools.propose({ title: "Create issues", data: { repo: "acme/web", issues: [{ title: "Fix login", priority: "high" }] }, editable: ["issues", "issues.title"] })\`
- Tools the approved work calls ask permission again unless \`allow\` names their permission: \`allow: [{ action: "shell", resources: ["gh issue create *"] }]\`. Without \`resources\` it covers every use of the action. The rules last until the script ends.`

/** What a call saves to wait on its form again, also in a fresh process where the form has to be shown anew. */
const Saved = Schema.Struct({ formID: Form.ID, input: Propose.Input, fields: Form.Fields })
type Saved = typeof Saved.Type
const decodeSaved = Schema.decodeUnknownOption(Saved)

export const Plugin = {
  id: "opencode.tool.propose",
  effect: Effect.fn("ProposeTool.Plugin")(function* (ctx: Context) {
    const forms = yield* Form.Service
    const permission = yield* Permission.Service
    const flags = yield* Flag.Service

    const show = Effect.fnUntraced(function* (saved: Saved, context: Tool.Context) {
      const parent = yield* CodeModeTool.Parent
      const message = Propose.plainMessage(saved.input)
      yield* forms
        .create({
          id: saved.formID,
          sessionID: context.sessionID,
          title: saved.input.title,
          metadata: {
            kind: "propose",
            tool: { messageID: context.messageID, id: parent ?? context.id },
            ...(message === "" ? {} : { message, plainFallback: true }),
            ...(saved.input.allow?.length ? { allow: saved.input.allow } : {}),
          },
          fields: saved.fields,
        })
        .pipe(Effect.mapError((error) => new ToolFailure({ message: `Invalid proposal: ${error.message}`, error })))
    })

    const execute = Tool.durable<Propose.Input, typeof Propose.Output, Schema.Json>({
      start: Effect.fnUntraced(function* (input, context) {
        if (context.automation !== undefined)
          return yield* new ToolFailure({ message: "Nobody can approve a proposal while an automation runs" })
        yield* permission
          .assert({ action: name, resources: ["*"], ...Permission.invocation(context) })
          .pipe(Effect.mapError((error) => new ToolFailure({ message: "Permission denied: propose", error })))
        const invalid = Propose.validate(input)
        if (invalid) return yield* new ToolFailure({ message: `Invalid proposal: ${invalid}` })
        const saved = { formID: Form.ID.create(), input, fields: Propose.toFormFields(input) }
        yield* show(saved, context)
        return Schema.encodeSync(Saved)(saved)
      }),
      wait: Effect.fnUntraced(function* (data, context) {
        const decoded = decodeSaved(data)
        if (Option.isNone(decoded)) return yield* new ToolFailure({ message: "The saved proposal can't be read." })
        const saved = decoded.value
        // Forms live in memory, so a script resumed after a server handoff shows its card again.
        const state = yield* forms
          .wait(saved.formID)
          .pipe(
            Effect.catchTag("Form.NotFoundError", () =>
              show(saved, context).pipe(Effect.andThen(forms.wait(saved.formID).pipe(Effect.orDie))),
            ),
          )
        if (state.status === "cancelled" && state.message !== undefined)
          return yield* new ToolFailure({ message: state.message })
        // Deliberate defect tunnel, as for a declined permission (see Permission.assert).
        if (state.status === "cancelled") return yield* Effect.die(new Permission.DeclinedError())
        const parent = yield* CodeModeTool.Parent
        if (parent !== undefined)
          yield* permission.grant(
            { messageID: context.messageID, id: parent },
            Propose.toPermissionRules(saved.input.allow),
          )
        const { data: approved, edited, note } = Propose.apply(saved.input, saved.fields, state.answer)
        return {
          output: { data: approved, ...(edited ? { edited } : {}) },
          content: [
            `The user approved the proposal "${saved.input.title}" with these values: ${JSON.stringify(approved)}`,
            ...(note ? [note] : []),
          ].join("\n"),
          metadata: edited ? { edited, note } : {},
        }
      }),
      cancel: (data) =>
        Option.match(decodeSaved(data), {
          onNone: () => Effect.void,
          onSome: (saved) => forms.cancel(saved.formID).pipe(Effect.ignore),
        }),
    })

    yield* ctx.tool
      .transform((editor) => {
        if (!flags.current().propose.enabled) return
        editor.add({
          name,
          options: { codemode: { pinned: true, description: codeModeDescription } },
          description,
          input: Propose.Input,
          output: Propose.Output,
          execute,
        })
      })
      .pipe(Effect.orDie)
  }),
}

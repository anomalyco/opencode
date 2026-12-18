import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionOutputLimit } from "@opencode/core/session/output-limit"
import { DateTime, Effect } from "effect"
import { it } from "./lib/effect"

const assistant = (id: string, text: string, options: { readonly completed?: boolean; readonly error?: boolean } = {}) =>
  SessionMessage.Assistant.make({
    id: SessionMessage.ID.make(id),
    type: "assistant",
    agent: Agent.ID.make("build"),
    model: { id: Model.ID.make("model"), providerID: Provider.ID.make("provider") },
    content: [SessionMessage.AssistantText.make({ type: "text", text })],
    time: {
      created: DateTime.makeUnsafe(0),
      ...(options.completed === false ? {} : { completed: DateTime.makeUnsafe(1) }),
    },
    ...(options.error ? { error: { type: "test", message: "boom" } } : {}),
  })

const continuation = (id: string) =>
  SessionMessage.Synthetic.make({
    id: SessionMessage.ID.make(id),
    type: "synthetic",
    text: SessionOutputLimit.CONTINUE_AFTER_OUTPUT_LIMIT,
    time: { created: DateTime.makeUnsafe(0) },
  })

const idle = (id: string) =>
  SessionMessage.Idle.make({
    id: SessionMessage.ID.make(id),
    type: "idle",
    outcome: "succeeded",
    time: { created: DateTime.makeUnsafe(1) },
  })

const ids = (turns: ReadonlyArray<ReadonlyArray<SessionMessage.Assistant>>) =>
  turns.map((turn) => turn.map((message) => String(message.id)))

describe("SessionOutputLimit.turnAnswers", () => {
  it.effect("joins every direct continuation segment and skips earlier narration", () =>
    Effect.sync(() => {
      const turns = SessionOutputLimit.turnAnswers([
        assistant("msg_narration", "Checking the tests"),
        assistant("msg_part_1", "Section 1"),
        continuation("msg_cont_1"),
        assistant("msg_part_2", " and 2"),
        continuation("msg_cont_2"),
        assistant("msg_final", " and 3"),
        idle("msg_idle"),
      ])
      expect(ids(turns)).toEqual([["msg_part_1", "msg_part_2", "msg_final"]])
    }),
  )

  it.effect("does not join continuation notices across user, other synthetic, idle, or failed boundaries", () =>
    Effect.sync(() => {
      expect(
        ids(
          SessionOutputLimit.turnAnswers([
            assistant("msg_before_user", "First"),
            SessionMessage.User.make({
              id: SessionMessage.ID.make("msg_user"),
              type: "user",
              text: "New prompt",
              time: { created: DateTime.makeUnsafe(0) },
            }),
            continuation("msg_cont_after_user"),
            assistant("msg_after_user", "Second"),
            idle("msg_idle"),
          ]),
        ),
      ).toEqual([["msg_after_user"]])
      expect(
        ids(
          SessionOutputLimit.turnAnswers([
            assistant("msg_before_notice", "First"),
            continuation("msg_cont_1"),
            SessionMessage.Synthetic.make({
              id: SessionMessage.ID.make("msg_notice"),
              type: "synthetic",
              text: "Unrelated notice",
              time: { created: DateTime.makeUnsafe(0) },
            }),
            assistant("msg_after_notice", "Second"),
            idle("msg_idle"),
          ]),
        ),
      ).toEqual([["msg_after_notice"]])
      expect(
        ids(
          SessionOutputLimit.turnAnswers([
            assistant("msg_old_part", "Old"),
            idle("msg_idle"),
            continuation("msg_cont_after_idle"),
            assistant("msg_new_turn", "New"),
            idle("msg_idle_2"),
          ]),
        ),
      ).toEqual([["msg_old_part"], ["msg_new_turn"]])
      expect(
        ids(
          SessionOutputLimit.turnAnswers([
            assistant("msg_failed_part", "Partial"),
            continuation("msg_cont_failed"),
            assistant("msg_failed", "Failed", { error: true }),
            idle("msg_idle"),
          ]),
        ),
      ).toEqual([])
    }),
  )

  it.effect("drops an incomplete final assistant and its continuation segments", () =>
    Effect.sync(() => {
      const turns = SessionOutputLimit.turnAnswers([
        assistant("msg_complete", "Finished"),
        assistant("msg_incomplete", "Still streaming", { completed: false }),
        idle("msg_idle"),
      ])
      expect(ids(turns)).toEqual([])
    }),
  )
})

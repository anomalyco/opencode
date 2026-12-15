import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import type { Job } from "@opencode/core/job"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { SubagentCompletion } from "@opencode/core/session/subagent-completion"
import { DateTime, Effect } from "effect"
import { it } from "./lib/effect"

const recovery = {
  kind: "subagent" as const,
  parentSessionID: SessionSchema.ID.make("ses_deliver_parent"),
  childSessionID: SessionSchema.ID.make("ses_deliver_child"),
  agent: "explore",
  description: "Deliver report",
}

type SyntheticInput = Parameters<SubagentCompletion.SyntheticSession["synthetic"]>[0]

describe("SubagentCompletion", () => {
  it.effect("leaves the report body unchanged when no background work runs", () =>
    Effect.sync(() => {
      const child = SessionSchema.ID.make("ses_child")
      expect(SubagentCompletion.formatBody("Report body", child)).toBe("Report body")
      expect(SubagentCompletion.formatBody("Report body", child, [])).toBe("Report body")
    }),
  )

  it.effect("formats shell, image, and subagent items with descendant session context", () =>
    Effect.sync(() => {
      const child = SessionSchema.ID.make("ses_child")
      const grandchild = SessionSchema.ID.make("ses_grandchild")
      const other = SessionSchema.ID.make("ses_other")
      expect(
        SubagentCompletion.formatBody("Report body", child, [
          { kind: "shell", sessionID: child, shellID: "shell_1", command: "bun test\n  --watch" },
          { kind: "shell", sessionID: grandchild, shellID: "shell_2", command: "  echo   hi  " },
          { kind: "image", sessionID: child, path: "/tmp/chart.png", model: "openai/gpt-image-1" },
          { kind: "image", sessionID: other, path: "/tmp/other.png", model: "acme/image" },
          {
            kind: "subagent",
            sessionID: child,
            childSessionID: grandchild,
            agent: "explore",
            description: "Audit\n routes",
          },
        ]),
      ).toBe(
        [
          "Report body",
          "",
          "Background work still running:",
          "- shell (shell_1): bun test --watch",
          "- shell (shell_2, in ses_grandchild): echo hi",
          "- image (openai/gpt-image-1): /tmp/chart.png",
          "- image (acme/image, in ses_other): /tmp/other.png",
          "- subagent (explore, sessionID: ses_grandchild): Audit routes",
        ].join("\n"),
      )
    }),
  )

  it.effect("joins texts of several assistant messages with a blank line and returns NO_TEXT when empty", () =>
    Effect.sync(() => {
      const assistant = (id: string, ...texts: string[]) =>
        SessionMessage.Assistant.make({
          id: SessionMessage.ID.make(id),
          type: "assistant",
          agent: Agent.ID.make("build"),
          model: { id: Model.ID.make("model"), providerID: Provider.ID.make("provider") },
          content: texts.map((text) => SessionMessage.AssistantText.make({ type: "text", text })),
          time: { created: DateTime.makeUnsafe(0), completed: DateTime.makeUnsafe(1) },
        })
      expect(SubagentCompletion.texts([])).toBe(SubagentCompletion.NO_TEXT)
      expect(SubagentCompletion.texts([assistant("msg_1", "First", "Same turn"), assistant("msg_2")])).toBe("First\n\nSame turn")
      expect(SubagentCompletion.texts([assistant("msg_1", "First"), assistant("msg_2", "Second")])).toBe(
        "First\n\nSecond",
      )
      expect(SubagentCompletion.answers([])).toBe(SubagentCompletion.NO_TEXT)
      expect(
        SubagentCompletion.answers([
          [assistant("msg_1", "First half "), assistant("msg_2", "second half")],
          [assistant("msg_3", "Next turn")],
        ]),
      ).toBe("First half second half\n\nNext turn")
    }),
  )

  it.effect("hides a recorded outstanding snapshot when delivered with join enabled", () =>
    Effect.gen(function* () {
      const notificationID = SessionMessage.ID.create()
      const sent: SyntheticInput[] = []
      const sessions: SubagentCompletion.SyntheticSession = {
        synthetic: (input) =>
          Effect.sync(() => {
            sent.push(input)
            return input
          }),
      }
      const jobs = {
        completeBackground: () => Effect.void,
      } satisfies Pick<Job.Interface, "completeBackground">
      yield* SubagentCompletion.deliver(
        sessions,
        jobs,
        {
          status: "completed",
          output: "Joined result",
          notificationID,
          recovery: {
            ...recovery,
            outstanding: [
              { kind: "shell", sessionID: recovery.childSessionID, shellID: "shell_1", command: "bun test" },
            ],
          },
        },
        { join: true },
      )
      expect(sent).toHaveLength(1)
      expect(sent[0]?.text).toBe(
        [
          '<background-result kind="subagent" sessionID="ses_deliver_child" state="completed" description="Deliver report">',
          "Joined result",
          "</background-result>",
        ].join("\n"),
      )
      expect(sent[0]?.text).not.toContain("Background work still running:")
      expect(sent[0]?.text).not.toContain('state="running"')
    }),
  )

  it.effect("labels a completed report with pending background work as running, only in the model text", () =>
    Effect.gen(function* () {
      const notificationID = SessionMessage.ID.create()
      const sent: SyntheticInput[] = []
      const completed: SessionMessage.ID[] = []
      const sessions: SubagentCompletion.SyntheticSession = {
        synthetic: (input) =>
          Effect.sync(() => {
            sent.push(input)
            return input
          }),
      }
      const jobs = {
        completeBackground: (id: SessionMessage.ID) =>
          Effect.sync(() => {
            completed.push(id)
          }),
      } satisfies Pick<Job.Interface, "completeBackground">

      yield* SubagentCompletion.deliver(sessions, jobs, {
        status: "completed",
        output: "All green",
        notificationID,
        recovery: {
          ...recovery,
          outstanding: [{ kind: "shell", sessionID: recovery.childSessionID, shellID: "shell_1", command: "bun test" }],
        },
      })
      yield* SubagentCompletion.deliver(sessions, jobs, { status: "error", error: "boom", recovery })
      yield* SubagentCompletion.deliver(sessions, jobs, { status: "cancelled", recovery })
      // A running job has nothing to report and must not be acknowledged.
      yield* SubagentCompletion.deliver(sessions, jobs, { status: "running", recovery })
      yield* SubagentCompletion.deliver(sessions, jobs, { status: "completed", output: "All done", recovery })

      expect(sent).toHaveLength(4)
      expect(sent[0]?.text).toBe(
        [
          '<background-result kind="subagent" sessionID="ses_deliver_child" state="running" description="Deliver report">',
          "All green",
          "",
          "Background work still running:",
          "- shell (shell_1): bun test",
          "</background-result>",
        ].join("\n"),
      )
      expect(sent[0]?.metadata?.state).toBe("completed")
      expect(sent[3]?.text).toBe(
        [
          '<background-result kind="subagent" sessionID="ses_deliver_child" state="completed" description="Deliver report">',
          "All done",
          "</background-result>",
        ].join("\n"),
      )
      expect(sent[1]?.text).toBe(
        [
          '<background-result kind="subagent" sessionID="ses_deliver_child" state="error" description="Deliver report">',
          "boom",
          "</background-result>",
        ].join("\n"),
      )
      expect(sent[2]?.text).toBe(
        [
          '<background-result kind="subagent" sessionID="ses_deliver_child" state="cancelled" description="Deliver report">',
          "Subagent cancelled",
          "</background-result>",
        ].join("\n"),
      )
      expect(completed).toEqual([notificationID])
    }),
  )

  it.effect("preserves a pre-formatted cancelled body so restart replay keeps running-work context", () =>
    Effect.gen(function* () {
      const notificationID = SessionMessage.ID.create()
      const sent: SyntheticInput[] = []
      const sessions: SubagentCompletion.SyntheticSession = {
        synthetic: (input) =>
          Effect.sync(() => {
            sent.push(input)
            return input
          }),
      }
      const jobs = {
        completeBackground: () => Effect.void,
      } satisfies Pick<Job.Interface, "completeBackground">
      const output = ["Subagent cancelled", "", "Background work still running:", "- shell (shell_1): bun test"].join(
        "\n",
      )

      yield* SubagentCompletion.deliver(sessions, jobs, { status: "cancelled", output, notificationID, recovery })
      yield* SubagentCompletion.deliver(sessions, jobs, { status: "cancelled", error: "Cancel failed", recovery })

      expect(sent[0]?.text).toBe(
        [
          '<background-result kind="subagent" sessionID="ses_deliver_child" state="cancelled" description="Deliver report">',
          output,
          "</background-result>",
        ].join("\n"),
      )
      expect(sent[1]?.text).toBe(
        [
          '<background-result kind="subagent" sessionID="ses_deliver_child" state="cancelled" description="Deliver report">',
          "Cancel failed",
          "</background-result>",
        ].join("\n"),
      )
    }),
  )
})

import { describe, expect, test } from "bun:test"
import type { SessionNotification } from "@agentclientprotocol/sdk"
import { ACPElicitation } from "../../src/acp/elicitation"
import {
  backgroundShell,
  childCreated,
  delivered,
  durableEvent,
  ephemeralEvent,
  permissionAsked,
  reasoningDelta,
  shellNotice,
  startSession,
  stepEnded,
  stepStarted,
  succeeded,
  textDelta,
  tokens,
  toolCalled,
  toolStarted,
  toolSucceeded,
  turn,
  usageUpdated,
} from "./wire-fixture"

const grandchild = {
  "opencode/child-session": { id: "ses_grandchild", parentID: "ses_child", depth: 2, title: "Deeper" },
}

describe("acp turn events over the wire", () => {
  test.each([
    {
      childSessionUpdates: false,
      parent: [
        {
          sessionUpdate: "tool_call",
          toolCallId: "ses_grandchild:call_read",
          title: "Deeper: read",
          _meta: grandchild,
        },
        { sessionUpdate: "tool_call_update", toolCallId: "ses_grandchild:call_read", status: "in_progress" },
        { sessionUpdate: "tool_call_update", toolCallId: "ses_grandchild:call_read", status: "completed" },
      ],
      child: [],
    },
    {
      childSessionUpdates: true,
      parent: [],
      child: [
        { childSessionId: "ses_child", depth: 1, type: "status", status: "created" },
        { childSessionId: "ses_child", type: "status", status: "running" },
        {
          childSessionId: "ses_grandchild",
          parentSessionId: "ses_child",
          depth: 2,
          title: "Deeper",
          status: "created",
        },
        {
          childSessionId: "ses_grandchild",
          update: { sessionUpdate: "tool_call", toolCallId: "ses_grandchild:call_read" },
        },
        { childSessionId: "ses_grandchild", update: { sessionUpdate: "tool_call_update", status: "in_progress" } },
        { childSessionId: "ses_grandchild", update: { sessionUpdate: "tool_call_update", status: "completed" } },
        { childSessionId: "ses_grandchild", type: "status", status: "completed" },
        { childSessionId: "ses_background", type: "status", status: "created" },
        {
          childSessionId: "ses_background",
          type: "model",
          model: { id: "small", providerID: "test", variant: "high" },
        },
        { childSessionId: "ses_child", type: "status", status: "completed" },
        { childSessionId: "ses_child", type: "usage", tokens: tokens(7) },
        { childSessionId: "ses_background", type: "status", status: "running" },
        { childSessionId: "ses_background", type: "update", update: { sessionUpdate: "agent_message_chunk" } },
        { childSessionId: "ses_background", type: "status", status: "completed" },
        { childSessionId: "ses_background", type: "usage", tokens: tokens(9) },
        { childSessionId: "ses_background", type: "model", model: { id: "large", providerID: "test" } },
        { childSessionId: "ses_background", type: "usage", tokens: tokens(12) },
      ],
    },
  ])(
    "shows nested and background child work and routes its permissions (child capability: $childSessionUpdates)",
    async (row) => {
      await using acp = await startSession({
        capabilities: { childSessionUpdates: row.childSessionUpdates },
        onPrompt: ({ sessionID, id }) =>
          acp.server.prompts.length > 1
            ? turn(
                sessionID,
                id,
                stepStarted("ses_background", { id: "large", providerID: "test" }),
                usageUpdated("ses_background", tokens(12)),
              )
            : turn(
                sessionID,
                id,
                childCreated("ses_child", sessionID, "Explore code"),
                durableEvent("session.execution.started", { sessionID: "ses_child" }),
                childCreated("ses_grandchild", "ses_child", "Deeper"),
                toolStarted("ses_grandchild", "call_read", "read"),
                toolCalled("ses_grandchild", "call_read", { path: "/workspace/src/index.ts" }),
                permissionAsked("ses_grandchild", "perm_child", {
                  action: "read",
                  source: { type: "tool", messageID: "msg_child", id: "call_read" },
                }),
                toolSucceeded("ses_grandchild", "call_read", {}, "source"),
                succeeded("ses_grandchild"),
                childCreated("ses_background", sessionID, "Research", {
                  id: "small",
                  providerID: "test",
                  variant: "high",
                }),
                succeeded("ses_child"),
                usageUpdated("ses_child", tokens(7)),
              ),
        permission: () => ({ outcome: { outcome: "selected", optionId: "once" } }),
      })

      expect((await acp.prompt(acp.sessionId, "hello")).stopReason).toBe("end_turn")
      const responded = turnUpdates(acp.updates).length
      acp.server.send(
        durableEvent("session.execution.started", { sessionID: "ses_background" }),
        permissionAsked("ses_background", "perm_background", {
          action: "read",
          metadata: { path: "/workspace/notes.md" },
        }),
        textDelta("ses_background", "msg_background", "late"),
        succeeded("ses_background"),
        usageUpdated("ses_background", tokens(9)),
        permissionAsked("ses_background", "perm_after_end", { action: "read" }),
      )
      await acp.until(() => acp.server.replies.length === 2, "child permission replies")
      expect(turnUpdates(acp.updates).slice(responded)).toEqual([])
      expect((await acp.prompt(acp.sessionId, "again")).stopReason).toBe("end_turn")

      expect(turnUpdates(acp.updates).map((item) => item.update)).toMatchObject(row.parent)
      expect(acp.childUpdates).toMatchObject(row.child)
      expect(acp.permissions).toMatchObject([
        {
          sessionId: acp.sessionId,
          toolCall: {
            toolCallId: "ses_grandchild:call_read",
            title: "Deeper: /workspace/src/index.ts",
            _meta: grandchild,
          },
        },
        {
          sessionId: acp.sessionId,
          toolCall: {
            toolCallId: "ses_background:perm_background",
            title: "Research: /workspace/notes.md",
            _meta: {
              "opencode/child-session": { id: "ses_background", parentID: acp.sessionId, depth: 1, title: "Research" },
            },
          },
        },
      ])
      expect(acp.server.replies).toEqual([
        { sessionID: "ses_grandchild", requestID: "perm_child", decision: "once" },
        { sessionID: "ses_background", requestID: "perm_background", decision: "once" },
      ])
    },
  )

  test("does not duplicate background child text or reasoning across prompts", async () => {
    await using acp = await startSession({
      capabilities: { childSessionUpdates: true },
      onPrompt: ({ sessionID, id, text }) => {
        if (text === "launch") return turn(sessionID, id, childCreated("ses_background", sessionID, "Research"))
        return turn(
          sessionID,
          id,
          durableEvent("session.text.ended", {
            sessionID: "ses_background",
            assistantMessageID: "msg_bg",
            ordinal: 0,
            text: "hello",
          }),
          durableEvent("session.reasoning.ended", {
            sessionID: "ses_background",
            assistantMessageID: "msg_bg",
            ordinal: 0,
            text: "thi",
          }),
          succeeded("ses_background"),
        )
      },
    })

    expect((await acp.prompt(acp.sessionId, "launch")).stopReason).toBe("end_turn")
    acp.server.send(
      durableEvent("session.execution.started", { sessionID: "ses_background" }),
      textDelta("ses_background", "msg_bg", "hel", 0),
      reasoningDelta("ses_background", "msg_bg", "thi", 0),
    )
    await acp.until(() => acp.childUpdates.length === 4, "background child deltas")

    expect((await acp.prompt(acp.sessionId, "chat")).stopReason).toBe("end_turn")
    const chunks = acp.childUpdates.filter((item) => item.type === "update")
    expect(chunks).toMatchObject([
      { childSessionId: "ses_background", update: { sessionUpdate: "agent_message_chunk", content: { text: "hel" } } },
      { childSessionId: "ses_background", update: { sessionUpdate: "agent_thought_chunk", content: { text: "thi" } } },
      { childSessionId: "ses_background", update: { sessionUpdate: "agent_message_chunk", content: { text: "lo" } } },
    ])
  })

  test("streams resumed parent turns after background children report across prompts", async () => {
    await using acp = await startSession({
      permission: () => ({ outcome: { outcome: "selected", optionId: "once" } }),
      onPrompt: ({ sessionID, id, text }) => {
        if (text === "launch")
          return turn(
            sessionID,
            id,
            childCreated("ses_first", sessionID, "First"),
            childCreated("ses_second", sessionID, "Second"),
          )
        if (text === "followup")
          return turn(sessionID, id, durableEvent("session.execution.started", { sessionID: "ses_first" }))
        return turn(
          sessionID,
          id,
          textDelta("ses_second", "msg_child_2", "older child during chat"),
          textDelta(sessionID, "msg_chat", "chat reply"),
        )
      },
    })
    const sessionID = acp.sessionId

    expect((await acp.prompt(sessionID, "launch")).stopReason).toBe("end_turn")
    acp.server.send(
      textDelta("ses_first", "msg_child", "child only"),
      succeeded("ses_first"),
      ...turn(sessionID, "msg_report_1", textDelta(sessionID, "msg_reaction_1", "first reaction")),
      textDelta(sessionID, "msg_stale", "stale"),
    )
    await acp.waitForUpdate(({ update }) => JSON.stringify(update).includes("first reaction"))

    expect((await acp.prompt(sessionID, "chat")).stopReason).toBe("end_turn")
    acp.server.send(
      permissionAsked("ses_second", "perm_second", { action: "read" }),
      succeeded("ses_second"),
      ...turn(sessionID, "msg_report_2", textDelta(sessionID, "msg_reaction_2", "second reaction")),
    )
    await acp.waitForUpdate(({ update }) => JSON.stringify(update).includes("second reaction"))
    await acp.until(() => acp.server.replies.length === 1, "second child permission reply")

    expect((await acp.prompt(sessionID, "followup")).stopReason).toBe("end_turn")
    acp.server.send(
      succeeded("ses_first"),
      ...turn(sessionID, "msg_report_3", textDelta(sessionID, "msg_reaction_3", "followup reaction")),
    )
    await acp.waitForUpdate(({ update }) => JSON.stringify(update).includes("followup reaction"))

    expect(acp.server.replies).toEqual([{ sessionID: "ses_second", requestID: "perm_second", decision: "once" }])
    expect(turnUpdates(acp.updates).map(({ update }) => update)).toMatchObject([
      { messageId: "msg_reaction_1", content: { text: "first reaction" } },
      { messageId: "msg_chat", content: { text: "chat reply" } },
      { messageId: "msg_reaction_2", content: { text: "second reaction" } },
      { messageId: "msg_reaction_3", content: { text: "followup reaction" } },
    ])
  })

  test("streams resumed turns after background shells finish", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id, text }) =>
        turn(
          sessionID,
          id,
          ...backgroundShell(sessionID, `sh_${text}`),
          // The second shell finishes as its turn ends: the notice is queued in it but wakes the session afterwards.
          ...(text === "second" ? [shellNotice(sessionID, "msg_notice_second", "sh_second")] : []),
        ),
    })
    const sessionID = acp.sessionId

    expect((await acp.prompt(sessionID, "first")).stopReason).toBe("end_turn")
    acp.server.send(
      shellNotice(sessionID, "msg_notice_first", "sh_first"),
      ...turn(sessionID, "msg_notice_first", textDelta(sessionID, "msg_reaction_1", "first reaction")),
    )
    await acp.waitForUpdate(({ update }) => JSON.stringify(update).includes("first reaction"))

    expect((await acp.prompt(sessionID, "second")).stopReason).toBe("end_turn")
    acp.server.send(...turn(sessionID, "msg_notice_second", textDelta(sessionID, "msg_reaction_2", "second reaction")))
    await acp.waitForUpdate(({ update }) => JSON.stringify(update).includes("second reaction"))

    expect(
      turnUpdates(acp.updates)
        .map(({ update }) => update)
        .filter((update) => update.sessionUpdate === "agent_message_chunk"),
    ).toMatchObject([
      { messageId: "msg_reaction_1", content: { text: "first reaction" } },
      { messageId: "msg_reaction_2", content: { text: "second reaction" } },
    ])
  })

  test("streams successive wakes after end_turn without a tracked child or shell", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id, text }) => turn(sessionID, id, textDelta(sessionID, id, text)),
    })
    const sessionID = acp.sessionId
    expect((await acp.prompt(sessionID, "launch")).stopReason).toBe("end_turn")

    // A pushed MCP event and a media completion both deliver new inbox items without another ACP prompt.
    acp.server.send(
      ...turn(sessionID, "msg_event", textDelta(sessionID, "msg_event_reply", "event reply")),
      ...turn(sessionID, "msg_media", textDelta(sessionID, "msg_media_reply", "media reply")),
    )
    await acp.waitForUpdate(({ update }) => JSON.stringify(update).includes("media reply"))

    expect((await acp.prompt(sessionID, "next")).stopReason).toBe("end_turn")
    expect(
      turnUpdates(acp.updates)
        .map(({ update }) => update)
        .filter((update) => update.sessionUpdate === "agent_message_chunk"),
    ).toMatchObject([
      { content: { text: "launch" } },
      { content: { text: "event reply" } },
      { content: { text: "media reply" } },
      { content: { text: "next" } },
    ])
  })

  test("streams a wake that starts during admission of the next prompt", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id, text }) =>
        text === "launch"
          ? turn(sessionID, id)
          : [
              delivered(sessionID, "msg_wake"),
              textDelta(sessionID, "msg_background", "background"),
              ...turn(sessionID, id, textDelta(sessionID, "msg_next", "next")),
            ],
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    expect((await acp.prompt(sessionID, "next")).stopReason).toBe("end_turn")
    expect(turnUpdates(acp.updates).map(({ update }) => update)).toMatchObject([
      { messageId: "msg_background", content: { text: "background" } },
      { messageId: "msg_next", content: { text: "next" } },
    ])
  })

  test("a slash command leaves an active wake streaming", async () => {
    await using acp = await startSession()
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(delivered(sessionID, "msg_wake"), textDelta(sessionID, "msg_reply", "before"))
    await acp.waitForUpdate(({ update }) => update.sessionUpdate === "agent_message_chunk")
    expect((await acp.prompt(sessionID, "/review")).stopReason).toBe("end_turn")
    acp.server.send(textDelta(sessionID, "msg_reply", "after"), succeeded(sessionID))
    await acp.prompt(sessionID, "next")
    expect(turnUpdates(acp.updates).map(({ update }) => update)).toMatchObject([
      { messageId: "msg_reply", content: { text: "before" } },
      { messageId: "msg_reply", content: { text: "after" } },
    ])
  })

  test("streams the rest of an active wake until the new prompt is delivered", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id, text }) =>
        text === "launch"
          ? turn(sessionID, id)
          : [
              textDelta(sessionID, "msg_wake_reply", "after"),
              stepEnded(sessionID, "msg_wake_reply", { finish: "length" }),
              ...turn(sessionID, id, textDelta(sessionID, "msg_next", "next")),
            ],
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(delivered(sessionID, "msg_wake"), textDelta(sessionID, "msg_wake_reply", "before"))
    await acp.waitForUpdate(({ update }) => update.sessionUpdate === "agent_message_chunk")
    expect(await acp.prompt(sessionID, "next")).toEqual({ stopReason: "end_turn", _meta: {} })
    expect(turnUpdates(acp.updates).map(({ update }) => update)).toMatchObject([
      { messageId: "msg_wake_reply", content: { text: "before" } },
      { messageId: "msg_wake_reply", content: { text: "after" } },
      { messageId: "msg_next", content: { text: "next" } },
    ])
  })

  test("cancels unsupported session forms so execution can continue", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id }) => [
        delivered(sessionID, id),
        ephemeralEvent("form.created", {
          form: {
            id: "frm_question",
            sessionID,
            title: "Questions",
            metadata: { kind: "question" },
            fields: [{ key: "q0", title: "Choice", type: "string" }],
          },
        }),
      ],
      onFormCancel: ({ sessionID, formID }) => [
        ephemeralEvent("form.cancelled", { sessionID, id: formID }),
        succeeded(sessionID),
      ],
    })

    expect((await acp.prompt(acp.sessionId, "hello")).stopReason).toBe("end_turn")
    expect(acp.server.cancelledForms).toEqual([
      { sessionID: acp.sessionId, formID: "frm_question", message: ACPElicitation.UnshownQuestionMessage },
    ])
    expect(acp.elicitations).toEqual([])
  })

  test("steers a running session and leaves an idle one alone", async () => {
    await using acp = await startSession()
    const steer = () =>
      acp.requestExt("_session/steering", { sessionId: acp.sessionId, prompt: [{ type: "text", text: "redirect" }] })

    expect(await steer()).toEqual({ outcome: "promptRequired", reason: "noRunningTurn" })
    expect(acp.server.submissions).toEqual([])

    acp.server.active.add(acp.sessionId)
    expect(await steer()).toEqual({ outcome: "injected" })
    expect(acp.server.prompts).toEqual([expect.objectContaining({ text: "redirect", delivery: "steer", resume: false })])
  })
})

function turnUpdates(updates: readonly SessionNotification[]) {
  return updates.filter(
    (item) => item.update.sessionUpdate !== "available_commands_update" && item.update.sessionUpdate !== "usage_update",
  )
}

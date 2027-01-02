import { describe, expect, test } from "bun:test"
import type { AnyRequest, CreateElicitationResponse, RequestPermissionResponse } from "@agentclientprotocol/sdk"
import type { OpenCodeEventEncoded } from "@opencode/protocol/groups/event"
import { Global } from "@opencode/util/global"
import fs from "node:fs/promises"
import path from "node:path"
import { tmpdir } from "../fixture/tmpdir"
import {
  childCreated,
  delivered,
  durableEvent,
  fileDiff,
  ephemeralEvent,
  interrupted,
  makeSession,
  permissionAsked,
  startSession,
  startWire,
  succeeded,
  textDelta,
  toolCalled,
  toolStarted,
  toolSucceeded,
  turn,
  type Wire,
} from "./wire-fixture"

const allowOnce = () => ({ outcome: { outcome: "selected", optionId: "once" } }) as const

describe("acp permissions over the wire", () => {
  test("forwards allow-once and allow-always selections to the server", async () => {
    const selections: Record<string, () => RequestPermissionResponse> = {
      call_once: allowOnce,
      call_always: () => ({ outcome: { outcome: "selected", optionId: "always" } }),
      perm_selected_reject: () => ({ outcome: { outcome: "selected", optionId: "reject" } }),
      perm_cancelled: () => ({ outcome: { outcome: "cancelled" } }),
      perm_failed: () => {
        throw new Error("client permission UI failed")
      },
    }
    await using acp = await startSession({
      onPrompt: ({ sessionID, id }) =>
        turn(
          sessionID,
          id,
          toolStarted(sessionID, "call_once", "shell"),
          toolCalled(sessionID, "call_once", { command: "printf hello" }),
          toolStarted(sessionID, "call_always", "read"),
          toolCalled(sessionID, "call_always", { path: "/workspace/file.ts" }),
          permissionAsked(sessionID, "perm_once", {
            action: "shell",
            save: ["printf *"],
            metadata: { command: "printf hello" },
            source: { type: "tool", messageID: "msg_allow", id: "call_once" },
          }),
          permissionAsked(sessionID, "perm_always", {
            action: "read",
            save: ["*"],
            metadata: { path: "/workspace/file.ts" },
            source: { type: "tool", messageID: "msg_allow", id: "call_always" },
          }),
          permissionAsked(sessionID, "perm_selected_reject"),
          permissionAsked(sessionID, "perm_cancelled"),
          permissionAsked(sessionID, "perm_failed"),
        ),
      permission: (request) => selections[request.toolCall.toolCallId](),
    })

    expect(await acp.prompt(acp.sessionId, "hello")).toMatchObject({ stopReason: "end_turn" })

    expect(acp.permissions[0]).toMatchObject({
      sessionId: acp.sessionId,
      toolCall: {
        toolCallId: "call_once",
        status: "pending",
        title: "printf hello",
        kind: "execute",
        locations: [{ path: "/workspace" }],
        rawInput: { command: "printf hello", cwd: "/workspace" },
      },
      options: [
        { optionId: "once", kind: "allow_once", name: "Allow once" },
        { optionId: "always", kind: "allow_always", name: "Always allow" },
        { optionId: "reject", kind: "reject_once", name: "Reject" },
      ],
    })
    expect(acp.permissions[1]).toMatchObject({
      sessionId: acp.sessionId,
      toolCall: {
        toolCallId: "call_always",
        status: "pending",
        title: "/workspace/file.ts",
        kind: "read",
        locations: [{ path: "/workspace/file.ts" }],
        rawInput: { path: "/workspace/file.ts" },
      },
    })
    expect(decisions(acp)).toEqual([
      ["perm_once", "once"],
      ["perm_always", "always"],
      ["perm_selected_reject", "reject"],
      ["perm_cancelled", "reject"],
      ["perm_failed", "reject"],
    ])
  })

  test("omits Always allow when a permission request has no save patterns", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id }) =>
        turn(sessionID, id, permissionAsked(sessionID, "perm_nosave", { action: "shell" })),
      permission: allowOnce,
    })

    expect(await acp.prompt(acp.sessionId, "hello")).toMatchObject({ stopReason: "end_turn" })
    expect(acp.permissions[0]?.options).toEqual([
      { optionId: "once", kind: "allow_once", name: "Allow once" },
      { optionId: "reject", kind: "reject_once", name: "Reject" },
    ])
  })

  test("shows the reason a permission hook gives for asking", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id }) =>
        turn(
          sessionID,
          id,
          permissionAsked(sessionID, "perm_reason", { action: "shell", message: "Flagged by policy" }),
          permissionAsked(sessionID, "perm_plain", { action: "shell" }),
        ),
      permission: allowOnce,
    })

    expect(await acp.prompt(acp.sessionId, "hello")).toMatchObject({ stopReason: "end_turn" })
    expect(acp.permissions.map((request) => request.toolCall.content)).toEqual([
      [{ type: "content", content: { type: "text", text: "Flagged by policy" } }],
      undefined,
    ])
  })

  test.each<[string, string, string, (sessionID: string, id: string) => OpenCodeEventEncoded]>([
    ["session/request_permission", "perm", "reject", (sessionID, id) => permissionAsked(sessionID, id)],
    ["elicitation/create", "frm", "cancelled", (sessionID, id) => question(sessionID, id)],
  ])(
    "cancelling the turn cancels its pending %s and settles queued asks without sending them",
    async (method, prefix, outcome, ask) => {
      const pendingUntilAborted =
        <Response>(cancelled: Response) =>
        (_request: unknown, signal: AbortSignal) =>
          new Promise<Response>((resolve) => signal.addEventListener("abort", () => resolve(cancelled), { once: true }))
      await using acp = await startSession({
        capabilities: { elicitation: true },
        onPrompt: ({ sessionID, id }) => [
          delivered(sessionID, id),
          ask(sessionID, `${prefix}_pending`),
          ask(sessionID, `${prefix}_queued`),
        ],
        onInterrupt: ({ sessionID }) => [interrupted(sessionID)],
        permission: pendingUntilAborted<RequestPermissionResponse>({ outcome: { outcome: "cancelled" } }),
        elicitation: pendingUntilAborted<CreateElicitationResponse>({ action: "cancel" }),
      })

      const prompt = acp.prompt(acp.sessionId, "hello")
      await acp.until(() => acp.permissions.length + acp.elicitations.length === 1, "the pending ask")
      await acp.notify("session/cancel", { sessionId: acp.sessionId })

      expect(await prompt).toMatchObject({ stopReason: "cancelled" })
      const settled = () => [
        ...acp.server.replies.map((reply) => [reply.requestID, reply.decision]),
        ...acp.server.cancelledForms.map((form) => [form.formID, "cancelled"]),
      ]
      await acp.until(() => settled().length === 2, "both asks settled")
      expect(settled()).toEqual([
        [`${prefix}_pending`, outcome],
        [`${prefix}_queued`, outcome],
      ])
      expect(acp.server.repliedForms).toEqual([])
      const asked = acp.received.filter(
        (message): message is AnyRequest => "method" in message && "id" in message && message.method === method,
      )
      expect(asked).toHaveLength(1)
      expect(acp.received).toContainEqual({
        jsonrpc: "2.0",
        method: "$/cancel_request",
        params: { requestId: asked[0]?.id },
      })
    },
  )

  test("withdraws a child's permission settled elsewhere after a sibling wakes the parent", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id }) =>
        turn(
          sessionID,
          id,
          childCreated("ses_first", sessionID, "First"),
          childCreated("ses_second", sessionID, "Second"),
        ),
      permission: untilWithdrawn,
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(permissionAsked("ses_first", "perm_first"))
    await acp.until(() => acp.permissions.length === 1, "child permission")
    acp.server.send(
      succeeded("ses_second"),
      ...turn(sessionID, "msg_second"),
      ephemeralEvent("permission.replied", { sessionID: "ses_first", requestID: "perm_first", reply: "once" }),
      succeeded("ses_first"),
      ...turn(sessionID, "msg_first", textDelta(sessionID, "msg_reply", "first finished")),
    )

    await acp.waitForUpdate(
      ({ update }) => update.sessionUpdate === "agent_message_chunk" && update.messageId === "msg_reply",
    )
    await acp.until(() => acp.received.some((message) => "method" in message && message.method === "$/cancel_request"))
    expect(acp.server.replies).toEqual([])
  })

  test("keeps a wake's outstanding child permissions across a new prompt", async () => {
    const first = Promise.withResolvers<RequestPermissionResponse>()
    await using acp = await startSession({
      onPrompt: ({ sessionID, id, text }) =>
        text === "launch" ? turn(sessionID, id) : turn(sessionID, id, textDelta(sessionID, "msg_next", "next")),
      permission: (request) => (request.toolCall.toolCallId === "ses_first:perm_first" ? first.promise : allowOnce()),
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(
      ...turn(
        sessionID,
        "msg_wake",
        childCreated("ses_first", sessionID, "First"),
        childCreated("ses_second", sessionID, "Second"),
        permissionAsked("ses_first", "perm_first"),
        permissionAsked("ses_second", "perm_second"),
      ),
    )
    await acp.until(() => acp.permissions.length === 1, "first child permission")
    expect((await acp.prompt(sessionID, "next")).stopReason).toBe("end_turn")
    expect(acp.received.some((message) => "method" in message && message.method === "$/cancel_request")).toBe(false)
    expect(acp.server.replies).toEqual([])
    first.resolve(allowOnce())
    await acp.until(() => acp.server.replies.length === 2, "both children answered")
    expect(decisions(acp)).toEqual([
      ["perm_first", "once"],
      ["perm_second", "once"],
    ])
  })

  test("keeps a wake's pending permission until another client answers it during prompt admission", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id, text }) =>
        text === "launch" ? turn(sessionID, id) : [textDelta(sessionID, "msg_wake_reply", "waiting")],
      permission: untilWithdrawn,
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(delivered(sessionID, "msg_wake"), permissionAsked(sessionID, "perm_wake"))
    await acp.until(() => acp.permissions.length === 1, "wake permission")
    const prompt = acp.prompt(sessionID, "next")
    await acp.waitForUpdate(({ update }) => update.sessionUpdate === "agent_message_chunk")
    const cancelled = () => acp.received.some((message) => "method" in message && message.method === "$/cancel_request")
    expect(cancelled()).toBe(false)
    acp.server.send(
      ephemeralEvent("permission.replied", { sessionID, requestID: "perm_wake", reply: "once" }),
      ...turn(sessionID, acp.server.prompts[1].id),
    )
    expect((await prompt).stopReason).toBe("end_turn")
    await acp.until(cancelled)
    expect(acp.server.replies).toEqual([])
  })

  test("a child's permission during a later prompt does not hold up end_turn or its wake", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id, text }) =>
        text === "launch"
          ? turn(sessionID, id, childCreated("ses_child", sessionID, "First"))
          : turn(sessionID, id, permissionAsked("ses_child", "perm_child")),
      permission: untilWithdrawn,
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    const next = acp.prompt(sessionID, "next")
    await acp.until(() => acp.permissions.length === 1)
    expect((await next).stopReason).toBe("end_turn")
    acp.server.send(
      ephemeralEvent("permission.replied", { sessionID: "ses_child", requestID: "perm_child", reply: "once" }),
      succeeded("ses_child"),
      ...turn(sessionID, "msg_notice", textDelta(sessionID, "msg_reply", "finished")),
    )
    await acp.waitForUpdate(({ update }) => update.sessionUpdate === "agent_message_chunk")
    await acp.until(() => acp.received.some((message) => "method" in message && message.method === "$/cancel_request"))
    expect(decisions(acp)).toEqual([])
  })

  test("settles a queued prompt permission answered elsewhere while a child waits", async () => {
    const child = Promise.withResolvers<RequestPermissionResponse>()
    await using acp = await startSession({
      onPrompt: ({ sessionID, id, text }) =>
        text === "launch"
          ? turn(sessionID, id, childCreated("ses_child", sessionID, "First"))
          : [
              ...turn(sessionID, id, permissionAsked(sessionID, "perm_parent")),
              ephemeralEvent("permission.replied", { sessionID, requestID: "perm_parent", reply: "once" }),
            ],
      permission: () => child.promise,
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(permissionAsked("ses_child", "perm_child"))
    await acp.until(() => acp.permissions.length === 1)
    expect((await acp.prompt(sessionID, "next")).stopReason).toBe("end_turn")
    child.resolve(allowOnce())
    acp.server.send(permissionAsked("ses_child", "perm_later"))
    await acp.until(() => acp.server.replies.some((reply) => reply.requestID === "perm_later"))
    expect(decisions(acp)).toEqual([
      ["perm_child", "once"],
      ["perm_later", "once"],
    ])
  })

  test("cancelling the next prompt leaves older child permissions and forms open", async () => {
    const child = Promise.withResolvers<RequestPermissionResponse>()
    await using acp = await startSession({
      capabilities: { elicitation: true },
      onPrompt: ({ sessionID, id, text }) =>
        text === "launch"
          ? turn(sessionID, id, childCreated("ses_child", sessionID, "First"))
          : [delivered(sessionID, id), textDelta(sessionID, "msg_next", "next")],
      onInterrupt: ({ sessionID }) => [interrupted(sessionID)],
      permission: () => child.promise,
      elicitation: () => ({ action: "accept", content: { q0: "Bun" } }),
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(
      permissionAsked("ses_child", "perm_child", {
        source: { type: "tool", messageID: "msg_child", id: "call_child" },
      }),
      question("ses_child", "frm_child"),
    )
    await acp.until(() => acp.permissions.length === 1)
    const next = acp.prompt(sessionID, "next")
    await acp.waitForUpdate(({ update }) => update.sessionUpdate === "agent_message_chunk")
    await acp.notify("session/cancel", { sessionId: sessionID })
    expect((await next).stopReason).toBe("cancelled")
    expect(acp.received.some((message) => "method" in message && message.method === "$/cancel_request")).toBe(false)
    child.resolve(allowOnce())
    await acp.until(() => acp.server.repliedForms.length === 1)
    expect(decisions(acp)).toEqual([["perm_child", "once"]])
    expect(acp.server.cancelledForms).toEqual([])
  })

  test.each([
    ["before", "cancelled"],
    ["during", "cancelled"],
    ["during", "end_turn"],
  ] as const)("keeps an image job's permission raised %s a later prompt (%s)", async (when, reason) => {
    const overwrite = Promise.withResolvers<RequestPermissionResponse>()
    await using acp = await startSession({
      onPrompt: ({ sessionID, id, text }) =>
        text === "launch"
          ? turn(
              sessionID,
              id,
              toolStarted(sessionID, "call_image", "generate_image"),
              toolCalled(sessionID, "call_image", { path: "art.png" }),
              toolSucceeded(sessionID, "call_image", { jobID: "img_1" }, "started"),
            )
          : [delivered(sessionID, id), textDelta(sessionID, "msg_next", "next")],
      onInterrupt: ({ sessionID }) => [interrupted(sessionID)],
      permission: () => overwrite.promise,
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    const ask = async () => {
      acp.server.send(
        permissionAsked(sessionID, "perm_overwrite", {
          action: "edit",
          resources: ["art.png"],
          source: { type: "tool", messageID: "msg_tools", id: "call_image" },
        }),
      )
      await acp.until(() => acp.permissions.length === 1)
    }
    if (when === "before") await ask()
    const next = acp.prompt(sessionID, "next")
    await acp.waitForUpdate(({ update }) => update.sessionUpdate === "agent_message_chunk")
    if (when === "during") await ask()
    if (reason === "cancelled") await acp.notify("session/cancel", { sessionId: sessionID })
    if (reason === "end_turn") acp.server.send(succeeded(sessionID))
    expect((await next).stopReason).toBe(reason)
    expect(decisions(acp)).toEqual([])
    expect(acp.received.some((message) => "method" in message && message.method === "$/cancel_request")).toBe(false)
    overwrite.resolve(allowOnce())
    await acp.until(() => acp.server.replies.length === 1)
    expect(decisions(acp)).toEqual([["perm_overwrite", "once"]])
  })

  test("a script moving to the background keeps its permission open without delaying end_turn", async () => {
    const pending = Promise.withResolvers<RequestPermissionResponse>()
    await using acp = await startSession({
      onPrompt: ({ sessionID, id }) => [
        delivered(sessionID, id),
        toolStarted(sessionID, "call_script", "execute"),
        toolCalled(sessionID, "call_script", { code: "return await tools.read({ path: 'file' })" }),
        permissionAsked(sessionID, "perm_read", {
          action: "read",
          source: { type: "tool", messageID: "msg_tools", id: "call_script" },
        }),
      ],
      permission: () => pending.promise,
    })
    const sessionID = acp.sessionId
    const prompt = acp.prompt(sessionID, "launch")
    await acp.until(() => acp.permissions.length === 1)
    acp.server.send(toolSucceeded(sessionID, "call_script", { jobID: "cm_1" }, "backgrounded"), succeeded(sessionID))
    expect((await prompt).stopReason).toBe("end_turn")
    pending.resolve(allowOnce())
    await acp.until(() => acp.server.replies.length === 1)
    expect(decisions(acp)).toEqual([["perm_read", "once"]])
  })

  test("withdraws an interrupted wake's tool permission before the next prompt asks", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id, text }) =>
        text === "launch" ? turn(sessionID, id) : turn(sessionID, id, permissionAsked(sessionID, "perm_next")),
      permission: (request, signal) =>
        request.toolCall.toolCallId === "call_wake" ? untilWithdrawn(request, signal) : allowOnce(),
    })
    const sessionID = acp.sessionId
    await acp.prompt(sessionID, "launch")
    acp.server.send(
      delivered(sessionID, "msg_wake"),
      toolStarted(sessionID, "call_wake", "shell"),
      toolCalled(sessionID, "call_queued", { command: "pwd" }),
      permissionAsked(sessionID, "perm_wake", {
        source: { type: "tool", messageID: "msg_wake", id: "call_wake" },
      }),
      permissionAsked(sessionID, "perm_queued", {
        source: { type: "tool", messageID: "msg_wake", id: "call_queued" },
      }),
    )
    await acp.until(() => acp.permissions.length === 1)
    acp.server.send(interrupted(sessionID))
    expect((await acp.prompt(sessionID, "next")).stopReason).toBe("end_turn")
    expect(acp.received.filter((message) => "method" in message && message.method === "$/cancel_request")).toHaveLength(
      1,
    )
    expect(decisions(acp)).toEqual([["perm_next", "once"]])
  })

  test("lets a directly prompted child handle its own permissions and forms until closed", async () => {
    const child = "ses_child"
    const started = durableEvent("session.execution.started", { sessionID: child })
    await using acp = await startSession({
      capabilities: { elicitation: true },
      onPrompt: ({ sessionID, id }) =>
        sessionID === child
          ? turn(
              child,
              id,
              started,
              permissionAsked(child, "perm_child"),
              question(child, "frm_child"),
              childCreated("ses_nested", child, "Nested"),
              toolStarted("ses_nested", "call_read", "read"),
              toolCalled("ses_nested", "call_read", { path: "notes.md" }),
              permissionAsked("ses_nested", "perm_nested", {
                source: { type: "tool", messageID: "msg_tools", id: "call_read" },
              }),
              question("ses_nested", "frm_nested"),
              succeeded("ses_nested"),
            )
          : turn(sessionID, id, childCreated(child, sessionID, "Child"), succeeded(child)),
      permission: allowOnce,
      elicitation: () => ({ action: "accept", content: { q0: "Bun" } }),
    })
    await acp.prompt(acp.sessionId, "launch")
    acp.server.sessions.set(child, makeSession(child, { parentID: acp.sessionId }))
    await acp.request("session/resume", { sessionId: child, cwd: "/workspace", mcpServers: [] })
    await acp.prompt(child, "ask")
    acp.server.send(started, ...turn(child, "msg_wake", permissionAsked(child, "perm_wake")))
    await acp.until(() => acp.server.replies.some((reply) => reply.requestID === "perm_wake"))

    // Both listeners also see new descendants without a listener of their own after the prompt ends.
    acp.server.send(childCreated("ses_late", child, "Late"), permissionAsked("ses_late", "perm_late"))
    await acp.until(() => acp.server.replies.some((reply) => reply.requestID === "perm_late"))
    await acp.request("session/close", { sessionId: child })
    acp.server.send(started, permissionAsked(child, "perm_parent"))
    await acp.until(() => acp.server.replies.some((reply) => reply.requestID === "perm_parent"))
    expect(acp.permissions).toMatchObject([
      { sessionId: child },
      { sessionId: child, toolCall: { toolCallId: "ses_nested:call_read" } },
      { sessionId: child },
      { sessionId: child, toolCall: { toolCallId: "ses_late:perm_late" } },
      { sessionId: acp.sessionId },
    ])
    expect(decisions(acp)).toEqual([
      ["perm_child", "once"],
      ["perm_nested", "once"],
      ["perm_wake", "once"],
      ["perm_late", "once"],
      ["perm_parent", "once"],
    ])
    expect(acp.elicitations).toMatchObject([{ sessionId: child }, { sessionId: child }])
    expect(acp.server.repliedForms.map((reply) => reply.formID)).toEqual(["frm_child", "frm_nested"])
  })

  test("withdraws permission requests settled elsewhere and still asks the remaining one", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id }) => [
        delivered(sessionID, id),
        permissionAsked(sessionID, "perm_elsewhere"),
        permissionAsked(sessionID, "perm_queued"),
        permissionAsked(sessionID, "perm_remaining"),
      ],
      fetch: (request) => {
        if (request.path.endsWith("/permission/perm_remaining/reply")) acp.server.send(succeeded(acp.sessionId))
        return undefined
      },
      permission: (_request, signal) =>
        acp.permissions.length === 1
          ? new Promise((resolve) => {
              signal.addEventListener("abort", () => resolve({ outcome: { outcome: "cancelled" } }), { once: true })
            })
          : allowOnce(),
    })

    const prompt = acp.prompt(acp.sessionId, "hello")
    await acp.until(() => acp.permissions.length === 1, "permission request")
    acp.server.send(
      ephemeralEvent("permission.replied", { sessionID: acp.sessionId, requestID: "perm_queued", reply: "always" }),
      ephemeralEvent("permission.replied", { sessionID: acp.sessionId, requestID: "perm_elsewhere", reply: "always" }),
    )

    expect(await prompt).toMatchObject({ stopReason: "end_turn" })
    expect(acp.permissions.map((request) => request.toolCall.toolCallId)).toEqual(["perm_elsewhere", "perm_remaining"])
    expect(decisions(acp)).toEqual([["perm_remaining", "once"]])
    const cancels = acp.received.filter((message) => "method" in message && message.method === "$/cancel_request")
    expect(cancels).toHaveLength(1)
    expect(acp.logs).toEqual([])
  })
})

describe("acp edit previews over the wire", () => {
  test("previews added files as new and deleted files as empty", async () => {
    await using dir = await tmpdir()
    await Promise.all(
      Object.entries({
        "file.ts": "one\r\ntwo\r\n",
        "first.ts": "one\n",
        "second.ts": "alpha\n",
        "gone.ts": "gone\n",
        "stale.ts": "changed\n",
        "unpatched.ts": "changed\n",
      }).map(([name, content]) => fs.writeFile(path.join(dir.path, name), content)),
    )
    await fs.mkdir(path.join(dir.path, "folder"))
    const file = (name: string) => path.join(dir.path, name)
    const patch = (...lines: string[]) => ["*** Begin Patch", ...lines, "*** End Patch"].join("\n")
    const edit = (sessionID: string, call: string, tool: string, input: Record<string, unknown>, metadata = {}) => [
      toolStarted(sessionID, call, tool),
      toolCalled(sessionID, call, input),
      permissionAsked(sessionID, `perm_${call}`, {
        action: "edit",
        metadata,
        source: { type: "tool", messageID: "msg_edit", id: call },
      }),
    ]
    await using acp = await startWire({
      onPrompt: ({ sessionID, id }) =>
        turn(
          sessionID,
          id,
          ...edit(
            sessionID,
            "call_edit",
            "edit",
            { path: "file.ts", oldString: "one\ntwo", newString: "one\nthree" },
            { files: [fileDiff("file.ts", "one\r\ntwo\r\n", "one\r\nthree\r\n")] },
          ),
          ...edit(sessionID, "call_patch", "patch", {
            patchText: patch(
              "*** Update File: first.ts",
              "@@",
              "-one",
              "+two",
              "*** Update File: second.ts",
              "@@",
              "-alpha",
              "+beta",
            ),
          }),
          ...edit(
            sessionID,
            "call_write",
            "write",
            { path: "written.ts", content: "two\n" },
            { files: [fileDiff("written.ts", "", "two\n", "added")] },
          ),
          ...edit(sessionID, "call_add", "patch", { patchText: patch("*** Add File: added.ts", "+one") }),
          permissionAsked(sessionID, "perm_delete", {
            action: "edit",
            metadata: { files: [fileDiff("gone.ts", "gone\n", "", "deleted")] },
          }),
          permissionAsked(sessionID, "perm_stale", {
            action: "edit",
            resources: ["stale.ts"],
            metadata: { files: [fileDiff("stale.ts", "one\n", "two\n")] },
          }),
          permissionAsked(sessionID, "perm_folder", {
            action: "edit",
            resources: ["folder"],
            metadata: { files: [fileDiff("folder", "one\n", "two\n")] },
          }),
          ...edit(sessionID, "call_unpatched", "patch", {
            patchText: patch("*** Update File: unpatched.ts", "@@", "-one", "+two"),
          }),
        ),
      permission: allowOnce,
    })
    await acp.initialize()
    const session = await acp.newSession(dir.path)

    await acp.prompt(session.sessionId, "hello")

    expect(acp.permissions.map((request) => request.toolCall.content)).toEqual([
      [{ type: "diff", path: file("file.ts"), oldText: "one\r\ntwo\r\n", newText: "one\r\nthree\r\n" }],
      [
        { type: "diff", path: file("first.ts"), oldText: "one\n", newText: "two\n" },
        { type: "diff", path: file("second.ts"), oldText: "alpha\n", newText: "beta\n" },
      ],
      [{ type: "diff", path: file("written.ts"), oldText: null, newText: "two\n" }],
      [{ type: "diff", path: file("added.ts"), oldText: null, newText: "one\n" }],
      [{ type: "diff", path: file("gone.ts"), oldText: "gone\n", newText: "" }],
      undefined,
      undefined,
      undefined,
    ])
    expect(acp.permissions.slice(0, 2).map((request) => request.toolCall)).toMatchObject([
      { title: "file.ts", kind: "edit", locations: [{ path: file("file.ts") }] },
      { title: "2 files", kind: "edit", locations: [{ path: file("first.ts") }, { path: file("second.ts") }] },
    ])
    expect(acp.permissions.slice(5).map((request) => request.toolCall.locations)).toEqual([
      [{ path: file("stale.ts") }],
      [{ path: file("folder") }],
      [{ path: file("unpatched.ts") }],
    ])
    expect(acp.permissions[0]?.toolCall.name).toBe("edit")
    expect(acp.permissions[4]?.toolCall).not.toHaveProperty("name")
    expect(decisions(acp)).toHaveLength(8)
  })

  test("does not read a file outside the workspace for an external directory ask", async () => {
    await using dir = await tmpdir()
    await using outside = await tmpdir()
    const secret = path.join(outside.path, "secret.txt")
    await fs.writeFile(secret, "secret\n")
    const patchText = ["*** Begin Patch", `*** Delete File: ${secret}`, "*** End Patch"].join("\n")
    await using acp = await startWire({
      onPrompt: ({ sessionID, id }) =>
        turn(
          sessionID,
          id,
          toolStarted(sessionID, "call_patch", "patch"),
          toolCalled(sessionID, "call_patch", { patchText }),
          permissionAsked(sessionID, "perm_external", {
            action: "external_directory",
            metadata: { filepath: secret, parentDir: outside.path },
            source: { type: "tool", messageID: "msg_external", id: "call_patch" },
          }),
        ),
      permission: () => ({ outcome: { outcome: "selected", optionId: "reject" } }),
    })
    await acp.initialize()
    const session = await acp.newSession(dir.path)

    await acp.prompt(session.sessionId, "hello")

    expect(acp.permissions).toHaveLength(1)
    expect(acp.permissions[0]?.toolCall).toMatchObject({ title: secret, locations: [{ path: secret }] })
    expect(acp.permissions[0]?.toolCall.content).toBeUndefined()
    expect(JSON.stringify(acp.permissions[0])).not.toContain("secret\\n")
  })

  // https://github.com/anomalyco/opencode/issues/66975
  test("expands ~/ in permission request locations", async () => {
    const target = "~/opencode-acp-tilde-probe.txt"
    const expected = path.join(Global.Path.home, "opencode-acp-tilde-probe.txt")
    await using acp = await startSession({
      onPrompt: ({ sessionID, id }) =>
        turn(
          sessionID,
          id,
          toolStarted(sessionID, "call_write", "write"),
          toolCalled(sessionID, "call_write", { path: target, content: "hi" }),
          permissionAsked(sessionID, "perm_tilde", {
            action: "external_directory",
            metadata: { filepath: expected, parentDir: Global.Path.home },
            source: { type: "tool", messageID: "msg_tilde", id: "call_write" },
          }),
        ),
      permission: () => ({ outcome: { outcome: "selected", optionId: "reject" } }),
    })

    await acp.prompt(acp.sessionId, "hello")

    expect(acp.permissions).toHaveLength(1)
    expect(acp.permissions[0]?.toolCall).toMatchObject({
      title: target,
      locations: [{ path: expected }],
      rawInput: { path: target, content: "hi" },
    })
  })

  test("keeps core-resolved ~/ paths in permission metadata and resources under cwd", async () => {
    await using dir = await tmpdir()
    const target = path.join(dir.path, "~", "notes.txt")
    await Bun.write(target, "before\n")
    await using acp = await startWire({
      onPrompt: ({ sessionID, id }) =>
        turn(
          sessionID,
          id,
          toolStarted(sessionID, "call_write", "write"),
          toolCalled(sessionID, "call_write", { path: "./~/notes.txt", content: "after\n" }),
          permissionAsked(sessionID, "perm_edit", {
            action: "edit",
            metadata: { files: [fileDiff("~/notes.txt", "before\n", "after\n")] },
            source: { type: "tool", messageID: "msg_1", id: "call_write" },
          }),
          permissionAsked(sessionID, "perm_resource", {
            action: "edit",
            resources: ["~/notes.txt"],
          }),
        ),
      permission: () => ({ outcome: { outcome: "selected", optionId: "reject" } }),
    })
    await acp.initialize()
    const session = await acp.newSession(dir.path)

    await acp.prompt(session.sessionId, "hello")

    expect(acp.permissions[0]?.toolCall.locations).toEqual([{ path: target }])
    expect(acp.permissions[0]?.toolCall.content).toEqual([
      { type: "diff", path: target, oldText: "before\n", newText: "after\n" },
    ])
    expect(acp.permissions[1]?.toolCall.locations).toEqual([{ path: target }])
  })

  test("previews only regular files whose real path stays inside the workspace", async () => {
    await using dir = await tmpdir()
    await using outside = await tmpdir()
    const secret = path.join(outside.path, "secret.txt")
    await fs.writeFile(secret, "top secret contents\nline to change\n")
    await fs.writeFile(path.join(dir.path, "inside.ts"), "one\n")
    await fs.writeFile(path.join(dir.path, "big.txt"), "x".repeat(1024 * 1024 + 1))
    // Creating symlinks requires privileges on Windows.
    if (process.platform !== "win32") await fs.symlink(secret, path.join(dir.path, "link.txt"))
    const relative = path.relative(dir.path, secret)
    const file = (name: string) => path.join(dir.path, name)
    const patch = (...lines: string[]) => ["*** Begin Patch", ...lines, "*** End Patch"].join("\n")
    const edit = (sessionID: string, call: string, tool: string, input: Record<string, unknown>, metadata = {}) => [
      toolStarted(sessionID, call, tool),
      toolCalled(sessionID, call, input),
      permissionAsked(sessionID, `perm_${call}`, {
        action: "edit",
        metadata,
        source: { type: "tool", messageID: "msg_edit", id: call },
      }),
    ]
    await using acp = await startWire({
      onPrompt: ({ sessionID, id }) =>
        turn(
          sessionID,
          id,
          ...edit(sessionID, "call_symlink", "patch", { patchText: patch("*** Delete File: link.txt") }),
          ...edit(sessionID, "call_relative", "patch", {
            patchText: patch(`*** Update File: ${relative}`, "@@", "-line to change", "+changed"),
          }),
          ...edit(sessionID, "call_big", "patch", { patchText: patch("*** Delete File: big.txt") }),
          ...edit(
            sessionID,
            "call_files",
            "edit",
            { path: relative, oldString: "line to change", newString: "changed" },
            { files: [fileDiff(relative, "top secret contents\nline to change\n", "top secret contents\nchanged\n")] },
          ),
          ...edit(
            sessionID,
            "call_files_mixed",
            "edit",
            { path: "inside.ts", oldString: "one", newString: "two" },
            {
              files: [
                fileDiff("inside.ts", "one\n", "two\n"),
                fileDiff(relative, "top secret contents\nline to change\n", "top secret contents\nchanged\n"),
              ],
            },
          ),
          ...edit(sessionID, "call_mixed", "patch", {
            patchText: patch("*** Delete File: link.txt", "*** Update File: inside.ts", "@@", "-one", "+two"),
          }),
        ),
      permission: () => ({ outcome: { outcome: "selected", optionId: "reject" } }),
    })
    await acp.initialize()
    const session = await acp.newSession(dir.path)

    await acp.prompt(session.sessionId, "hello")

    expect(acp.permissions.map((request) => request.toolCall.content)).toEqual([
      undefined,
      undefined,
      undefined,
      undefined,
      [{ type: "diff", path: file("inside.ts"), oldText: "one\n", newText: "two\n" }],
      [{ type: "diff", path: file("inside.ts"), oldText: "one\n", newText: "two\n" }],
    ])
    expect(acp.permissions.map((request) => request.toolCall.title)).toEqual([
      file("link.txt"),
      secret,
      file("big.txt"),
      relative,
      "2 files",
      "2 files",
    ])
    expect(acp.permissions[0]?.toolCall.locations).toEqual([{ path: file("link.txt") }])
    expect(JSON.stringify(acp.permissions)).not.toContain("top secret contents")
  })

  test("previews files in the project root and the client's additional directories", async () => {
    await using project = await tmpdir()
    await using shared = await tmpdir()
    await using outside = await tmpdir()
    const cwd = path.join(project.path, "packages", "foo")
    await fs.mkdir(cwd, { recursive: true })
    const root = path.join(project.path, "package.json")
    const extra = path.join(shared.path, "notes.md")
    const secret = path.join(outside.path, "secret.txt")
    await fs.writeFile(root, "root\n")
    await fs.writeFile(extra, "extra\n")
    await fs.writeFile(secret, "top secret contents\n")
    const remove = (sessionID: string, call: string, file: string) => [
      toolStarted(sessionID, call, "patch"),
      toolCalled(sessionID, call, {
        patchText: ["*** Begin Patch", `*** Delete File: ${file}`, "*** End Patch"].join("\n"),
      }),
      permissionAsked(sessionID, `perm_${call}`, {
        action: "edit",
        metadata: {},
        source: { type: "tool", messageID: "msg_edit", id: call },
      }),
    ]
    await using acp = await startWire({
      onPrompt: ({ sessionID, id }) =>
        turn(
          sessionID,
          id,
          ...remove(sessionID, "call_root", root),
          ...remove(sessionID, "call_extra", extra),
          ...remove(sessionID, "call_outside", secret),
        ),
      permission: () => ({ outcome: { outcome: "selected", optionId: "reject" } }),
    })
    acp.server.catalog.projectDirectory = project.path
    await acp.initialize()
    const session = await acp.request("session/new", { cwd, additionalDirectories: [shared.path], mcpServers: [] })

    await acp.prompt(session.sessionId, "hello")

    expect(acp.permissions.map((request) => request.toolCall.content)).toEqual([
      [{ type: "diff", path: root, oldText: "root\n", newText: "" }],
      [{ type: "diff", path: extra, oldText: "extra\n", newText: "" }],
      undefined,
    ])
    expect(JSON.stringify(acp.permissions)).not.toContain("top secret contents")
  })

  test("does not treat a filesystem root project directory as a preview root", async () => {
    await using dir = await tmpdir()
    await using outside = await tmpdir()
    const secret = path.join(outside.path, "secret.txt")
    await fs.writeFile(secret, "top secret contents\n")
    await using acp = await startWire({
      onPrompt: ({ sessionID, id }) =>
        turn(
          sessionID,
          id,
          toolStarted(sessionID, "call_outside", "patch"),
          toolCalled(sessionID, "call_outside", {
            patchText: ["*** Begin Patch", `*** Delete File: ${secret}`, "*** End Patch"].join("\n"),
          }),
          permissionAsked(sessionID, "perm_outside", {
            action: "edit",
            metadata: {},
            source: { type: "tool", messageID: "msg_edit", id: "call_outside" },
          }),
        ),
      permission: () => ({ outcome: { outcome: "selected", optionId: "reject" } }),
    })
    acp.server.catalog.projectDirectory = path.parse(dir.path).root
    await acp.initialize()
    const session = await acp.newSession(dir.path)

    await acp.prompt(session.sessionId, "hello")

    expect(acp.permissions.map((request) => request.toolCall.content)).toEqual([undefined])
    expect(JSON.stringify(acp.permissions)).not.toContain("top secret contents")
  })

  test.each(["cwd", "additional directory"])(
    "previews files when the session's %s is a filesystem root",
    async (kind) => {
      await using dir = await tmpdir()
      await using other = await tmpdir()
      const file = path.join(other.path, "file.txt")
      const root = path.parse(file).root
      await fs.writeFile(file, "contents\n")
      await using acp = await startWire({
        onPrompt: ({ sessionID, id }) =>
          turn(
            sessionID,
            id,
            toolStarted(sessionID, "call_delete", "patch"),
            toolCalled(sessionID, "call_delete", {
              patchText: ["*** Begin Patch", `*** Delete File: ${file}`, "*** End Patch"].join("\n"),
            }),
            permissionAsked(sessionID, "perm_delete", {
              action: "edit",
              metadata: {},
              source: { type: "tool", messageID: "msg_edit", id: "call_delete" },
            }),
          ),
        permission: () => ({ outcome: { outcome: "selected", optionId: "reject" } }),
      })
      acp.server.catalog.projectDirectory = root
      await acp.initialize()
      const session = await acp.request("session/new", {
        cwd: kind === "cwd" ? root : dir.path,
        additionalDirectories: kind === "cwd" ? [] : [root],
        mcpServers: [],
      })

      await acp.prompt(session.sessionId, "hello")

      expect(acp.permissions.map((request) => request.toolCall.content)).toEqual([
        [{ type: "diff", path: file, oldText: "contents\n", newText: "" }],
      ])
    },
  )
})

function untilWithdrawn(_request: unknown, signal: AbortSignal) {
  return new Promise<RequestPermissionResponse>((resolve) => {
    signal.addEventListener("abort", () => resolve({ outcome: { outcome: "cancelled" } }), { once: true })
  })
}

function question(sessionID: string, id: string) {
  return ephemeralEvent("form.created", {
    form: {
      id,
      sessionID,
      title: "Questions",
      metadata: { kind: "question" },
      fields: [{ key: "q0", title: "Runtime", type: "string", options: [{ value: "Bun", label: "Bun" }] }],
    },
  })
}

function decisions(acp: Wire) {
  return acp.server.replies.map((reply) => [reply.requestID, reply.decision])
}

import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { SessionStore } from "../src/sessionStore.js";

describe("SessionStore", () => {
  it("merges streaming text, reasoning, tool calls, permissions, and forms for the active session", () => {
    const store = new SessionStore();
    store.upsertSession(
      {
        id: "ses_1",
        projectID: "prj_1",
        agent: "build",
        cost: 0,
        tokens: { input: 0, output: 0 },
        location: { directory: "/workspace" },
        time: { created: 1000, updated: 1000 },
      },
      true,
    );
    store.setActiveSession("ses_1", { messages: [] });

    store.applyEvent({
      type: "session.inbox.enqueued",
      data: {
        sessionID: "ses_1",
        inboxID: "evt_user_1",
        item: { type: "user", payload: { text: "Update hello.ts" }, delivery: "steer" },
      },
    });
    store.applyEvent({
      type: "session.inbox.delivered",
      data: { sessionID: "ses_1", inboxID: "evt_user_1" },
    });

    store.applyEvent({
      type: "session.execution.started",
      data: { sessionID: "ses_1" },
    });
    assert.equal(store.snapshot().sessionStatus.type, "busy");

    store.applyEvent({
      type: "session.step.started",
      data: {
        sessionID: "ses_1",
        assistantMessageID: "msg_ast_1",
        agent: "build",
        model: { providerID: "anthropic", id: "claude-sonnet" },
        started: 2000,
      },
    });
    store.applyEvent({
      type: "session.reasoning.started",
      data: { sessionID: "ses_1", assistantMessageID: "msg_ast_1", ordinal: 0 },
    });
    store.applyEvent({
      type: "session.reasoning.delta",
      data: { sessionID: "ses_1", assistantMessageID: "msg_ast_1", ordinal: 0, delta: "Checking files..." },
    });
    store.applyEvent({
      type: "session.tool.input.started",
      data: { sessionID: "ses_1", assistantMessageID: "msg_ast_1", id: "call_1", name: "edit" },
    });
    store.applyEvent({
      type: "session.tool.input.delta",
      data: { sessionID: "ses_1", assistantMessageID: "msg_ast_1", id: "call_1", delta: '{"path":"src/hello.ts"}' },
    });
    store.applyEvent({
      type: "session.tool.called",
      data: {
        sessionID: "ses_1",
        assistantMessageID: "msg_ast_1",
        id: "call_1",
        input: { path: "src/hello.ts" },
        executed: true,
      },
    });
    store.applyEvent({
      type: "permission.asked",
      data: {
        id: "per_1",
        sessionID: "ses_1",
        action: "edit",
        resources: ["src/hello.ts"],
      },
    });
    assert.equal(store.snapshot().permissions.length, 1);

    store.applyEvent({
      type: "permission.replied",
      data: { sessionID: "ses_1", requestID: "per_1", reply: "once" },
    });
    assert.equal(store.snapshot().permissions.length, 0);

    const toolSuccessEffect = store.applyEvent({
      type: "session.tool.success",
      data: {
        sessionID: "ses_1",
        assistantMessageID: "msg_ast_1",
        id: "call_1",
        content: [{ type: "text", text: "Edited src/hello.ts" }],
        executed: true,
      },
    });
    assert.equal(toolSuccessEffect.refreshDiffs, true);

    store.applyEvent({
      type: "session.text.started",
      data: { sessionID: "ses_1", assistantMessageID: "msg_ast_1", ordinal: 1 },
    });
    store.applyEvent({
      type: "session.text.delta",
      data: { sessionID: "ses_1", assistantMessageID: "msg_ast_1", ordinal: 1, delta: "Done updating " },
    });
    store.applyEvent({
      type: "session.text.ended",
      data: { sessionID: "ses_1", assistantMessageID: "msg_ast_1", ordinal: 1, text: "Done updating @src/hello.ts!" },
    });
    store.applyEvent({
      type: "session.step.ended",
      data: {
        sessionID: "ses_1",
        assistantMessageID: "msg_ast_1",
        finish: "stop",
        cost: 0.0025,
        tokens: { input: 100, output: 20 },
      },
    });
    store.applyEvent({
      type: "session.execution.succeeded",
      data: { sessionID: "ses_1" },
    });

    const snap = store.snapshot();
    assert.equal(snap.sessionStatus.type, "idle");
    assert.equal(snap.messages.length, 2);
    assert.equal(snap.messages[0]?.type, "user");
    if (snap.messages[0]?.type === "user") {
      assert.equal(snap.messages[0].text, "Update hello.ts");
    }

    const assistant = snap.messages[1];
    assert.equal(assistant?.type, "assistant");
    if (assistant?.type === "assistant") {
      assert.equal(assistant.content.length, 3);
      assert.deepEqual(assistant.content[0], { type: "reasoning", text: "Checking files..." });
      assert.equal(assistant.content[1]?.type, "tool");
      if (assistant.content[1]?.type === "tool") {
        assert.equal(assistant.content[1].name, "edit");
        assert.equal(assistant.content[1].state.status, "completed");
      }
      assert.deepEqual(assistant.content[2], { type: "text", text: "Done updating @src/hello.ts!" });
      assert.equal(assistant.cost, 0.0025);
    }
  });

  it("tracks form.created and form.replied lifecycle", () => {
    const store = new SessionStore();
    store.setActiveSession("ses_form");

    store.applyEvent({
      type: "form.created",
      data: {
        form: {
          id: "frm_1",
          sessionID: "ses_form",
          title: "Pick a branch name",
          fields: [{ key: "branch", type: "string", title: "Branch" }],
        },
      },
    });
    assert.equal(store.snapshot().forms.length, 1);

    store.applyEvent({
      type: "form.replied",
      data: { id: "frm_1", sessionID: "ses_form", answer: { branch: "feat/test" } },
    });
    assert.equal(store.snapshot().forms.length, 0);
  });
});

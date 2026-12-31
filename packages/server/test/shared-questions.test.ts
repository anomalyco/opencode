import { expect, test } from "bun:test"
import type { SessionQuestion } from "@opencode/core/session/question"
import { Event } from "@opencode/schema/event"
import { Form } from "@opencode/schema/form"
import { AbsolutePath } from "@opencode/schema/schema"
import { SessionID } from "@opencode/schema/session-id"
import { SharedQuestions } from "../src/shared-questions"

function pending(): SessionQuestion.Recent {
  return {
    form: {
      id: Form.ID.create(),
      sessionID: "ses_question",
      title: "Question",
      fields: [{ type: "string", key: "q0" }],
    },
    messageID: "msg_question",
    toolID: "call_1",
    created: 2,
    settled: null,
    createdBy: "other",
    settledBy: null,
    owner: "other",
    pid: 42,
    state: { status: "pending" },
    location: { directory: AbsolutePath.make("/project"), workspaceID: undefined },
    busy: 1,
    idle: null,
    outcome: null,
  }
}

test("a remote question reaches the feed once and refreshes history only when the owner goes idle", () => {
  const changes = SharedQuestions.changes("local", 1)
  const row = pending()
  const answer = { q0: "yes" }
  const replied = { ...row, settled: 3, settledBy: "other", state: { status: "answered", answer } } as const
  expect(changes([row])).toMatchObject([
    { type: "form.created", location: row.location, metadata: { sharedQuestion: true }, data: { form: row.form } },
  ])
  expect(changes([row])).toEqual([])
  expect(changes([replied])).toMatchObject([{ type: "form.replied", data: { id: row.form.id, answer } }])
  expect(changes([replied])).toEqual([])
  const done = { ...replied, idle: 4, outcome: "succeeded" } as const
  expect(changes([done])).toMatchObject([
    { type: "session.status", metadata: { sharedQuestion: true }, data: { status: { type: "idle" } } },
  ])
  expect(changes([done])).toEqual([])
})

test("a question settled between scans replays in order without reopening it on the answering server", () => {
  const row = { ...pending(), state: { status: "cancelled" }, settled: 3, settledBy: "other" } as const
  const changes = SharedQuestions.changes("local", 1)
  expect(changes([row]).map((event) => event.type)).toEqual(["form.created", "form.cancelled"])
  expect(changes([row])).toEqual([])
  expect(SharedQuestions.changes("local", 1)([{ ...row, settledBy: "local" }])).toEqual([])
})

test("a write timestamped before subscription can commit after the first snapshot", () => {
  const previous = pending()
  const delayed = pending()
  const changes = SharedQuestions.changes("local", 5)
  expect(changes([previous])).toEqual([])
  expect(changes([previous, delayed])).toMatchObject([{ type: "form.created", data: { form: delayed.form } }])
  expect(changes([previous, delayed])).toEqual([])
})

test("a subscriber that saw a pending question receives its delayed settlement once", () => {
  const row = pending()
  const done = { ...row, settled: 3, settledBy: "other", state: { status: "cancelled" } } as const
  const changes = SharedQuestions.changes("local", 5)
  expect(changes([row])).toEqual([])
  expect(changes([done])).toMatchObject([{ type: "form.cancelled", data: { id: row.form.id } }])
  expect(changes([done])).toEqual([])
  expect(SharedQuestions.changes("local", 5)([done])).toEqual([])
})

test("a deletion clears pre-existing pending forms on peers once", () => {
  const peer = pending()
  const local = { ...pending(), owner: "local", createdBy: "local" }
  const watch = SharedQuestions.changes("local", 3)
  expect(watch([peer, local])).toEqual([])
  expect(watch([])).toMatchObject([
    { type: "form.cancelled", location: peer.location, data: { sessionID: peer.form.sessionID, id: peer.form.id } },
  ])
  expect(watch([])).toEqual([])
})

test("a local settlement or session deletion suppresses a second cancellation after a cascade", () => {
  const tracked: SharedQuestions.Pending = new Map()
  const watch = SharedQuestions.changes("local", 3, tracked)
  const replied = pending()
  const deleted = pending()
  expect(watch([replied, deleted])).toEqual([])
  SharedQuestions.forget(tracked, {
    id: Event.ID.create(),
    created: 3,
    type: "form.cancelled",
    data: { id: deleted.form.id, sessionID: "ses_unrelated" },
  })
  SharedQuestions.forget(tracked, {
    id: Event.ID.create(),
    created: 4,
    type: "form.replied",
    data: { id: replied.form.id, sessionID: replied.form.sessionID, answer: { q0: "yes" } },
  })
  expect(tracked.size).toBe(1)
  SharedQuestions.forget(tracked, {
    id: Event.ID.create(),
    created: 5,
    type: "session.deleted",
    data: { sessionID: SessionID.make(deleted.form.sessionID) },
    durable: { aggregateID: deleted.form.sessionID, seq: Event.Seq.make(1), version: Event.Version.make(2) },
  })
  expect(tracked.size).toBe(0)
  expect(watch([])).toEqual([])
})

test("a new prompt between scans cannot hide the answer from a waiting subscriber", () => {
  const row = pending()
  const watch = SharedQuestions.changes("local", 1)
  const late = SharedQuestions.changes("local", 7)
  const answered = {
    ...row,
    state: { status: "answered", answer: { q0: "yes" } },
    settled: 3,
    settledBy: "local",
    idle: 4,
    busy: 5,
  } as const
  const retained: number[] = []
  const retain = (settled: number) => retained.push(settled)
  expect(watch([row]).map((event) => event.type)).toEqual(["form.created"])
  expect(watch([answered], retain)).toEqual([])
  expect(late([answered], retain)).toEqual([])
  expect(retained.splice(0)).toEqual([3])
  const finished = { ...answered, idle: 8 }
  expect(watch([finished], retain)).toMatchObject([{ type: "session.status", created: 8 }])
  expect(watch([finished], retain)).toEqual([])
  expect(late([finished], retain)).toEqual([])
  expect(watch([{ ...finished, busy: 9, idle: 10 }], retain)).toEqual([])
  expect(retained).toEqual([])
})

test("local creations and settlements stay on the bus, and pending questions can predate the stream", () => {
  const changes = SharedQuestions.changes("local", 3)
  const local = { ...pending(), created: 4, owner: "local", createdBy: "local" }
  const remote = pending()
  expect(changes([local, remote])).toEqual([])
  const cancel = { state: { status: "cancelled" }, settled: 5 } as const
  expect(
    changes([
      { ...local, ...cancel, settledBy: "other" },
      { ...remote, ...cancel, settledBy: "local" },
    ]),
  ).toMatchObject([{ type: "form.cancelled", data: { id: local.form.id } }])
  expect(changes([{ ...remote, ...cancel, settledBy: "local", idle: 6 }])).toMatchObject([
    { type: "session.status", data: { sessionID: remote.form.sessionID } },
  ])
})

test("an orphaned question cannot pin the polling window or refresh an unrelated turn", () => {
  const watch = SharedQuestions.changes("local", 1)
  const row = pending()
  const retained: number[] = []
  const orphan = { ...row, settled: 4, state: { status: "cancelled" } } as const
  watch([row])
  expect(watch([orphan], (stamp) => retained.push(stamp))).toMatchObject([{ type: "form.cancelled" }])
  expect(retained).toEqual([])
  expect(watch([{ ...orphan, busy: 7, idle: 10 }])).toEqual([])
})

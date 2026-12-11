import { describe, expect, test } from "bun:test"
import { sideThreadMessages, sideThreadsOf } from "./side"

describe("side threads", () => {
  test("show only what follows the thread's notice", () => {
    const copied = { id: "msg_copied", type: "user" }
    const notice = { id: "msg_notice", type: "synthetic", metadata: { notice: "side-thread" } }
    const question = { id: "msg_question", type: "user" }

    expect(sideThreadMessages([copied, notice, question])).toEqual([question])
    // A compaction that replaced the notice leaves the whole history the thread's own.
    expect(sideThreadMessages([question])).toEqual([question])
  })

  test("list a session's side threads newest first, without forks or other sessions' threads", () => {
    const sessions = [
      { id: "ses_older", time: { created: 1 }, fork: { sessionID: "ses_main", side: true } },
      { id: "ses_fork", time: { created: 3 }, fork: { sessionID: "ses_main" } },
      { id: "ses_other", time: { created: 4 }, fork: { sessionID: "ses_other_main", side: true } },
      { id: "ses_newer", time: { created: 2 }, fork: { sessionID: "ses_main", side: true } },
    ]

    expect(sideThreadsOf(sessions, "ses_main").map((item) => item.id)).toEqual(["ses_newer", "ses_older"])
  })
})

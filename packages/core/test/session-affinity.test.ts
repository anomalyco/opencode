import { describe, expect, test } from "bun:test"
import { SessionAffinity } from "@opencode/core/session/affinity"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"

const parent = Session.ID.make("ses_affinity_parent")
const long = Session.ID.make(`ses_${"a".repeat(64)}`)
const child = (parentID: Session.ID, id = "ses_affinity_child") => ({ id: Session.ID.make(id), parentID })

describe("SessionAffinity.cacheKey", () => {
  test("keeps the key of top-level sessions and forks", () => {
    expect(SessionAffinity.cacheKey({ id: parent }, "build")).toBe(parent)
    expect(SessionAffinity.cacheKey({ id: long }, "build")).toBe(long)
    expect(
      SessionAffinity.cacheKey(
        {
          id: Session.ID.make("ses_affinity_fork"),
          fork: { sessionID: parent, boundary: { type: "before", messageID: SessionMessage.ID.make("msg_affinity") } },
        },
        "build",
      ),
    ).toBe(parent)
  })

  test("gives subagents of one parent and agent one key apart from the parent's", () => {
    const key = SessionAffinity.cacheKey(child(parent), "general")
    expect(key).toMatch(/^sub_[0-9a-f]{32}$/)
    expect(SessionAffinity.cacheKey(child(parent, "ses_affinity_sibling"), "general")).toBe(key)
    expect(SessionAffinity.cacheKey(child(parent), "explore")).not.toBe(key)
    expect(SessionAffinity.cacheKey(child(Session.ID.make("ses_affinity_other")), "general")).not.toBe(key)
  })

  test("fits a subagent key of a long parent ID within 64 characters", () => {
    const key = SessionAffinity.cacheKey(child(long), "a-custom-agent-with-a-rather-long-name")
    expect(key.length).toBeLessThanOrEqual(64)
    expect(key).not.toContain(long.slice(4))
  })
})

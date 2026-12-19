import { describe, expect, test } from "bun:test"
import { SessionAffinity } from "@opencode/core/session/affinity"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"

const parent = Session.ID.make("ses_affinity_parent")
const long = Session.ID.make(`ses_${"a".repeat(64)}`)
const fork = {
  id: Session.ID.make("ses_affinity_fork"),
  fork: { sessionID: parent, boundary: { type: "before" as const, messageID: SessionMessage.ID.make("msg_affinity") } },
}
const child = (parentID: Session.ID, id = "ses_affinity_child") => ({ id: Session.ID.make(id), parentID })

describe("SessionAffinity", () => {
  test("keeps top-level sessions and forks on their current key", () => {
    expect(SessionAffinity.cacheKey({ id: parent }, "build")).toBe(parent)
    expect(SessionAffinity.cacheKey({ id: long }, "build")).toBe(long)
    expect(SessionAffinity.cacheKey(fork, "build")).toBe(parent)
  })

  test("caches subagents of one parent and agent under one key apart from the parent's", () => {
    const key = SessionAffinity.cacheKey(child(parent), "general")
    expect(key).toMatch(/^sub_[0-9a-f]{32}$/)
    expect(SessionAffinity.cacheKey(child(parent, "ses_affinity_sibling"), "general")).toBe(key)
    expect(SessionAffinity.cacheKey(child(parent), "explore")).not.toBe(key)
    expect(SessionAffinity.cacheKey(child(Session.ID.make("ses_affinity_other")), "general")).not.toBe(key)
    expect(SessionAffinity.cacheKey(child(long), "a-custom-agent-with-a-rather-long-name").length).toBeLessThanOrEqual(64)
  })

  test("keeps subagents in their parent's session for conversation tracking", () => {
    expect(SessionAffinity.get(child(parent))).toBe(parent)
    expect(SessionAffinity.get(fork)).toBe(parent)
  })
})

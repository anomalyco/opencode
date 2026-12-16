import { describe, expect, test } from "bun:test"
import { SessionAffinity } from "@opencode/core/session/affinity"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"

const parent = Session.ID.make("ses_affinity_parent")
const long = Session.ID.make(`ses_${"a".repeat(64)}`)
const child = (parentID: Session.ID, id = "ses_affinity_child") => ({ id: Session.ID.make(id), parentID })

describe("SessionAffinity.get", () => {
  test("keeps the key of top-level sessions and forks", () => {
    expect(SessionAffinity.get({ id: parent })).toBe(parent)
    expect(SessionAffinity.get({ id: long })).toBe(long)
    expect(
      SessionAffinity.get({
        id: Session.ID.make("ses_affinity_fork"),
        fork: { sessionID: parent, boundary: { type: "before", messageID: SessionMessage.ID.make("msg_affinity") } },
      }),
    ).toBe(parent)
  })

  test("gives subagents of one parent one key apart from the parent's", () => {
    const key = SessionAffinity.get(child(parent))
    expect(key).toMatch(/^sub_[0-9a-f]{32}$/)
    expect(SessionAffinity.get(child(parent, "ses_affinity_sibling"))).toBe(key)
    expect(SessionAffinity.get(child(Session.ID.make("ses_affinity_other")))).not.toBe(key)
    expect(SessionAffinity.get(child(long)).length).toBeLessThanOrEqual(64)
  })
})

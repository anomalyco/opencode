import { describe, expect, test } from "bun:test"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionRecentText } from "@opencode/core/session/recent-text"
import { SessionStored } from "@opencode/core/session/stored"
import { DateTime } from "effect"

const hash = "6247830730e4c53f9a29f18be5baa480cbfa83f086e3bf9ca318b4ad0af07b4f"

const user = SessionStored.User.make({
  id: SessionMessage.ID.make("msg_recent_text_user"),
  type: "user",
  text: "Here is a screenshot.",
  time: { created: DateTime.makeUnsafe(0) },
  files: [{ uri: `media:${hash}`, mime: "image/png", name: "Screenshot.png", source: { type: "inline" } }],
})

describe("SessionRecentText.messageToText", () => {
  test("labels a stored user attachment by mime and name", () => {
    expect(SessionRecentText.messageToText(user)).toBe(
      "[User]: Here is a screenshot.\n[Attached image/png: Screenshot.png]",
    )
  })

  test("names the stored file of a user attachment kept in the recent text", () => {
    expect(SessionRecentText.messageToText(user, (ref) => `/blobs/${SessionStored.refHash(ref)}`)).toBe(
      `[User]: Here is a screenshot.\n[Attached image/png: Screenshot.png, saved read-only at "/blobs/${hash}"]`,
    )
  })
})

import type { SessionMessageAssistant } from "@opencode/client/promise"
import { expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { setMediaExperimentEnabled } from "./experiment"
import { createTurnShownMediaCache } from "./turn-shown"

const tool = (name: string): SessionMessageAssistant => ({
  id: "msg_1",
  type: "assistant",
  agent: "build",
  model: { id: "claude-sonnet-4", providerID: "anthropic" },
  time: { created: 1, completed: 2 },
  content: [
    {
      type: "tool",
      id: "tool_1",
      name: "execute",
      state: {
        status: "completed",
        input: { code: "" },
        content: [{ type: "file", mime: "image/png", uri: `media:${"a".repeat(64)}`, name }],
      },
      time: { created: 1 },
    },
  ],
})

test("works out a turn's shown media once for all of its rows, and lets it go with the last", () => {
  setMediaExperimentEnabled(true)
  const reads: string[] = []

  const turns = createTurnShownMediaCache(
    (turnID) => {
      reads.push(turnID)

      return [tool(`/work/${turnID}.png`)]
    },
    () => true,
  )

  const mount = () => createRoot((dispose) => ({ media: turns(() => "msg_user"), dispose }))
  const rows = [mount(), mount()]

  expect(rows.map((row) => row.media.tools())).toEqual([["/work/msg_user.png"], ["/work/msg_user.png"]])
  expect(reads).toEqual(["msg_user"])

  // The turn stays while one of its rows does.
  rows[0]?.dispose()
  expect(rows[1]?.media.tools()).toEqual(["/work/msg_user.png"])
  rows[1]?.dispose()

  // Once the last row goes, a row mounted again works it out afresh.
  const again = mount()
  expect(again.media.tools()).toEqual(["/work/msg_user.png"])
  expect(reads).toEqual(["msg_user", "msg_user"])
  again.dispose()
  setMediaExperimentEnabled(false)
})

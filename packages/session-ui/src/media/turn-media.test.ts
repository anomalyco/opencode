import type { SessionMessageAssistant } from "@opencode/client/promise"
import { expect, test } from "bun:test"
import { turnMedia } from "./turn-media"

const reply = (id: string, content: SessionMessageAssistant["content"]): SessionMessageAssistant => ({
  id,
  type: "assistant",
  agent: "build",
  model: { id: "claude-sonnet-4", providerID: "anthropic" },
  time: { created: 1, completed: 2 },
  content,
})

test("gathers the media every reply of a turn names, each once, and nothing from tools or thoughts", () => {
  const messages = [
    reply("msg_1", [
      { type: "reasoning", text: "I will write `out/thought.png`." },
      { type: "text", text: "Recorded `out/demo.mp4`." },
    ]),
    reply("msg_2", [{ type: "text", text: "Captured `out/shot.png` from `out/demo.mp4`; see `src/app.ts`." }]),
  ]

  expect(turnMedia(messages)).toEqual(["out/demo.mp4", "out/shot.png"])
  expect(turnMedia([])).toEqual([])
})

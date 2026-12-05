import type { SessionMessageAssistant } from "@opencode/client/promise"
import { expect, test } from "bun:test"
import { sameMediaFile } from "../components/markdown-image"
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

  // What the last reply already shows is left out, however it spells the path.
  expect(turnMedia(messages, "Captured `/work/app/out/shot.png`.")).toEqual(["out/demo.mp4"])
  expect(turnMedia(messages, "`out/demo.mp4` and `out/shot.png`")).toEqual([])
  expect(turnMedia(messages, "", ["/work/app/out/demo.mp4"])).toEqual(["out/shot.png"])
})

test.each([
  ["out/shot.png", "out/shot.png", true],
  ["/work/app/out/shot.png", "out/shot.png", true],
  ["shot.png", "C:\\work\\out\\shot.png", true],
  ["./out/shot.png", "out/shot.png", true],
  ["out/shot.png", "other/shot.png", false],
  ["screenshot.png", "shot.png", false],
])("%s and %s name one file: %s", (a, b, same) => {
  expect(sameMediaFile(a, b)).toBe(same)
})

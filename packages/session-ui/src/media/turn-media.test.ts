import type { SessionMessageAssistant, SessionMessageAssistantTool } from "@opencode/client/promise"
import { expect, test } from "bun:test"
import { sameMediaFile } from "../components/markdown-image"
import {
  sameMediaList,
  sameTurnMedia,
  turnGalleryMedia,
  turnMedia,
  turnMediaFolders,
  turnToolMedia,
} from "./turn-media"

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

test("finds a turn's files where their reply named a folder, the first reply winning", () => {
  const messages = [
    reply("msg_1", [
      { type: "text", text: "Saved `one.png` early. In `/tmp/pack/`: `one.png` and `two.png`, plus `/abs/three.png`." },
    ]),
    reply("msg_2", [{ type: "text", text: "Again in `/tmp/other/`: `two.png`, `four.png`." }]),
  ]

  // A file named before the folder and again after it is looked for there, as its inline mention is.
  expect(Object.fromEntries(turnMediaFolders(messages))).toEqual({
    "one.png": "/tmp/pack/one.png",
    "two.png": "/tmp/pack/two.png",
    "four.png": "/tmp/other/four.png",
  })
})

test("lists the named images of the turn's tool calls whose rows show", () => {
  const call = (id: string, name: string): SessionMessageAssistantTool => ({
    type: "tool",
    id,
    name: "execute",
    state: {
      status: "completed",
      input: { code: "" },
      content: [{ type: "file", mime: "image/png", uri: `media:${"a".repeat(64)}`, name }],
    },
    time: { created: 1 },
  })

  const messages = [reply("msg_1", [call("tool_1", "/tmp/shown.png"), call("tool_2", "/tmp/hidden.png")])]

  expect(turnToolMedia(messages)).toEqual(["/tmp/shown.png", "/tmp/hidden.png"])
  // An image whose call is hidden is not on screen, so a reply naming it still shows it.
  expect(turnToolMedia(messages, (content) => content.type === "tool" && content.id === "tool_1")).toEqual([
    "/tmp/shown.png",
  ])
})

test("compares lists of files by their entries", () => {
  expect(sameMediaList(["a.png", "b.png"], ["a.png", "b.png"])).toBe(true)
  expect(sameMediaList(["a.png"], ["a.png", "b.png"])).toBe(false)
  expect(sameMediaList(["b.png", "a.png"], ["a.png", "b.png"])).toBe(false)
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

test("gathers for the turn's gallery what neither its last reply nor a shown tool call shows", () => {
  const call: SessionMessageAssistantTool = {
    type: "tool",
    id: "tool_1",
    name: "execute",
    state: {
      status: "completed",
      input: { code: "" },
      content: [{ type: "file", mime: "image/png", uri: `media:${"a".repeat(64)}`, name: "/work/app/out/tool.png" }],
    },
    time: { created: 1 },
  }

  const messages = [
    reply("msg_1", [
      call,
      { type: "text", text: "Made `out/tool.png` and `out/early.png` in `/tmp/pack/`: `clip.mp4`." },
    ]),
    reply("msg_2", [{ type: "text", text: "Last: `out/late.png`." }]),
  ]

  // By default a file a shown tool call returned stays with the call.
  const media = turnGalleryMedia("msg_user", messages, "Last: `out/late.png`.", () => true)
  expect(media?.paths).toEqual(["out/early.png", "clip.mp4"])
  expect(media?.folders.get("clip.mp4")).toBe("/tmp/pack/clip.mp4")

  // A hidden tool call shows nothing, so its file is gathered too.
  expect(turnGalleryMedia("msg_user", messages, "", () => false)?.paths).toEqual([
    "out/tool.png",
    "out/early.png",
    "clip.mp4",
    "out/late.png",
  ])
  expect(turnGalleryMedia("msg_user", [], "", () => true)).toBeUndefined()

  expect(
    sameTurnMedia(
      media,
      turnGalleryMedia("msg_user", messages, "Last: `out/late.png`.", () => true),
    ),
  ).toBe(true)
  expect(sameTurnMedia(media, { ...media!, id: "msg_other" })).toBe(false)
  expect(sameTurnMedia(media, { ...media!, folders: new Map() })).toBe(false)
  expect(sameTurnMedia(undefined, undefined)).toBe(true)
})

import { expect, test } from "bun:test"
import { DateTime, Schema } from "effect"
import { SessionMessage } from "@opencode/schema/session-message"
import { SessionAsset } from "@opencode/core/session/asset"

const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
const created = { created: 100 }

test("reads a Windows server's file: URLs as its own paths", () => {
  const drafts = SessionAsset.extract(
    {
      id: SessionMessage.ID.make("msg_w"),
      type: "user",
      text: "Look",
      files: [{ data: png, mime: "image/png", source: { type: "uri", uri: "file:///C:/proj/out/a.png" } }],
      time: { created: DateTime.makeUnsafe(0) },
    },
    "C:\\proj",
  )
  expect(drafts.map((draft) => draft.candidates)).toEqual([["C:\\proj\\out\\a.png"]])
})

const decodeMessage = Schema.decodeUnknownSync(SessionMessage.Info)
const reply = (content: ReadonlyArray<unknown>) =>
  decodeMessage({
    id: "msg_r",
    type: "assistant",
    agent: "build",
    model: { providerID: "test", id: "test" },
    content,
    finish: "stop",
    time: { created: 110, completed: 120 },
  })
// A call still running when its content is undefined.
const call = (id: string, content?: ReadonlyArray<unknown>) => ({
  type: "tool",
  id,
  name: "render",
  executed: true,
  state: content ? { status: "completed", input: {}, content } : { status: "running", input: {}, metadata: {} },
  time: { created: 110 },
})
test("uses the environment home for tool paths and never roots a machine path in the project", () => {
  const written = (path: string) => ({
    ...call(path),
    name: "write",
    state: { status: "completed", input: { path }, content: [{ type: "text", text: "done" }] },
  })
  const message = reply([written("~/report.rtf"), written("gpu:/out/report.rtf")])
  expect(SessionAsset.extract(message, "/project", "/home/user").map((item) => item.candidates)).toEqual([
    ["/home/user/report.rtf"],
  ])
  expect(SessionAsset.extract(message, "/project")).toEqual([])
})

const image = (uri: string) => ({ type: "file", uri, mime: "image/png" })
const notice = (text: string) =>
  decodeMessage({
    id: "msg_n",
    type: "synthetic",
    text,
    metadata: { source: "generate_image", state: "completed" },
    time: created,
  })

test("names nothing for a malformed media: URI a tool returns", () => {
  const hash = "a".repeat(64)
  const drafts = SessionAsset.extract(reply([call("call_a", [image("media:oops"), image(`media:${hash}`)])]), "/proj")
  expect(drafts.map((draft) => [draft.slot, draft.hash])).toEqual([["tool:call_a:1", hash]])
})

test("keeps each asset's position while parallel calls complete out of order", () => {
  const shown = image(`data:image/png;base64,${png}`)
  const text = { type: "text", text: "See `a.png`" }
  const positions = (content: ReadonlyArray<unknown>) =>
    Object.fromEntries(SessionAsset.extract(reply(content), "/proj").map((draft) => [draft.slot, draft.position]))
  const first = positions([call("c1"), call("c2", [shown]), text])
  const both = positions([call("c1", [shown]), call("c2", [shown]), text])
  expect(both["tool:c2:0"]).toBe(first["tool:c2:0"]!)
  expect(both["text:0:0"]).toBe(first["text:0:0"]!)
  expect(both["tool:c1:0"]!).toBeLessThan(both["tool:c2:0"]!)
  expect(both["tool:c2:0"]!).toBeLessThan(both["text:0:0"]!)
})

test("checks no path on another host, whatever names it, unless the session's folder is there", () => {
  const share = "file:////evil/share/a.png"
  const user = decodeMessage({
    id: "msg_u",
    type: "user",
    text: "Look",
    files: [{ data: png, mime: "image/png", source: { type: "uri", uri: share } }],
    metadata: {
      attachments: [
        { name: "a.png", mime: "image/png", path: "\\\\evil\\share\\a.png" },
        { name: "b.png", mime: "image/png", path: "out\\b.png" },
      ],
    },
    time: created,
  })
  const candidates = (message: Parameters<typeof SessionAsset.extract>[0], directory: string) =>
    SessionAsset.extract(message, directory).map((draft) => [draft.slot, draft.candidates])
  // The file keeps its bytes, and the attachment on the other host shows nothing.
  expect(candidates(user, "C:\\proj")).toEqual([
    ["file:0", undefined],
    ["attachment:1", ["C:\\proj\\out\\b.png"]],
  ])
  expect(candidates(user, "\\\\nas\\share\\proj")).toEqual([
    ["file:0", undefined],
    ["attachment:1", ["\\\\nas\\share\\proj\\out\\b.png"]],
  ])
  // A session at the root of a POSIX server isn't on another host, so a path that is isn't checked. (POSIX reads
  // `//evil` in a file: URL as the folder /evil.)
  expect(candidates(user, "/")).toEqual([
    ["file:0", ["/evil/share/a.png"]],
    ["attachment:1", ["/out\\b.png"]],
  ])
  expect(
    candidates(
      reply([call("call_a", [image(share)]), { type: "text", text: "At \\\\evil\\share\\c.png" }]),
      "C:\\proj",
    ),
  ).toEqual([])
  expect(candidates(notice("Image request finished. Saved image: //evil/share/d.png (test/image)."), "/proj")).toEqual(
    [],
  )
})

test("reads every file a generated-image notice saved, also when it stopped early", () => {
  const saved = (text: string) => SessionAsset.extract(notice(text), "/proj").map((draft) => draft.candidates)
  expect(
    saved(
      "Image request finished. Saved 2 images: /o/a.png, /o/b (1).png (test/image).\nUse the read tool on these paths to view the images.",
    ),
  ).toEqual([["/o/a.png"], ["/o/b (1).png"]])
  expect(
    saved(
      "Saved 1 of 2 images: /o/a.png (test/image); stopped at /o/b.png: disk full (28).\nUse the read tool on the saved path to view the image.",
    ),
  ).toEqual([["/o/a.png"]])
  expect(saved("Image request finished. Saved image: /o/c (copy).png (test/image).")).toEqual([["/o/c (copy).png"]])
})

test("takes a generated file with a document's name for the media the notice says it saved", () => {
  expect(
    SessionAsset.extract(notice("Image request finished. Saved image: /o/a.pdf (test/image)."), "/proj").map(
      (draft) => [draft.type, draft.mime],
    ),
  ).toEqual([["image", "image/png"]])
})

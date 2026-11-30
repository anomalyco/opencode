import { ImageRenderable, InputRenderable, TextareaRenderable, VideoRenderable } from "@opentui/core"
import { expect, test } from "bun:test"
import { takeDraft } from "../src/component/prompt/draft-stash"
import type { Config } from "../src/config"
import { createAppFixture } from "./fixture/app"
import { waitForHighlightedFrame } from "./fixture/frame"
import { descendants, imageFixture, showsHeader, videoFixture } from "./fixture/media"
import { directory, json } from "./fixture/tui-client"

const videoBase64 = Buffer.from(await Bun.file(videoFixture).arrayBuffer()).toString("base64")
const imageBase64 = Buffer.from(await Bun.file(imageFixture).arrayBuffer()).toString("base64")
const videoURI = `data:video/mp4;base64,${videoBase64}`
const imageURI = `data:image/png;base64,${imageBase64}`
const richMedia = { experimental: { rich_media: true } }
const time = { created: 1, completed: 2 }
const location = { directory, project: { id: "proj_test", directory, canonical: directory } }
// The revert hides the newest message.
const session = {
  id: "ses_inline_media",
  title: "Inline media",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  agent: "build",
  model: { providerID: "demo", id: "model" },
  time: { created: 0, updated: 0 },
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  revert: { messageID: "msg_reverted" },
}
const inline = (data: string, mime: string, name: string) => ({ data, mime, source: { type: "inline" }, name })
// At 100 columns the tool's first three files fit before "+3 more".
const shots = [imageURI, videoURI, imageURI, videoURI, imageURI, videoURI].map((uri, index) => ({
  type: "file",
  uri,
  mime: uri.startsWith("data:video/") ? "video/mp4" : "image/png",
  name: `shot-${index}`,
}))
// Listed newest first, as the server pages them. The reverted image is not the tool's, so the viewer would count it.
const messages = [
  { type: "user", id: "msg_reverted", text: "Reverted", files: [inline("AAAA", "image/png", "gone.png")], time },
  {
    type: "synthetic",
    id: "msg_generated",
    time: { created: 3 },
    description: "Image generation",
    text: `Image request finished. Saved image: ${directory}/generated/image.png (provider/model).`,
    metadata: { source: "experimental_image_generate", state: "completed", path: `${directory}/generated/image` },
  },
  {
    type: "assistant",
    id: "msg_reply",
    agent: "build",
    model: { providerID: "demo", id: "model" },
    time,
    content: [
      // A text part before the one naming the video, so its tile must land under the right part.
      { type: "text", text: "Rendering the clip." },
      { type: "text", text: "Rendered `out/demo.mp4`." },
      {
        type: "tool",
        id: "call_shots",
        name: "screenshot",
        time,
        state: { status: "completed", input: {}, content: [{ type: "text", text: "captured" }, ...shots] },
      },
    ],
  },
  { type: "user", id: "msg_ask", text: "What happens", files: [inline(videoBase64, "video/mp4", "clip.mp4")], time },
]
// The transcript shows the user's video, the named video, the tool's first three files, and the generated image. The
// viewer shows each file once: the tool's files repeat one image and the user's video, so it holds the video, the named
// video, the image and the generated image, and leaves out the reverted message's image.
const transcriptTiles = { videos: 3, images: 3 }

async function openSession(config: Config.Info) {
  takeDraft(session.id)
  const sent = Promise.withResolvers<{ files?: { uri: string }[] }>()
  const setup = await createAppFixture({
    width: 100,
    height: 60,
    args: { sessionID: session.id },
    config: { animations: false, tabs: { enabled: false }, ...config },
    fetch: async (url, request) => {
      const rest = url.pathname.replace(/^\/api\/(experimental\/)?session\/ses_inline_media/, "")
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === "/api/fs/read/generated/image.png") return new Response(Bun.file(imageFixture))
      if (url.pathname === "/api/fs/read/out/demo.mp4") return new Response(Bun.file(videoFixture))
      // The remote server's check for the named video lists its directory. The startup listing has no path.
      if (url.pathname === "/api/fs/list" && url.searchParams.has("path"))
        return json({ location, data: [{ path: "out/demo.mp4", type: "file" }] })
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "demo", name: "Demo" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [{ id: "model", providerID: "demo", name: "Demo", variants: [] }] })
      if (rest === "/message") return json({ data: messages, cursor: {} })
      // Showing tool files again reads back the ones the store dropped while they were hidden.
      if (rest.startsWith("/message/")) return json({ data: messages.find((item) => `/message/${item.id}` === rest) })
      if (rest === "") return json({ data: session })
      if (rest === "/inbox") return json({ data: [] })
      if (rest === "/permission") return json({ data: [] })
      if (rest === "/revert/commit") return new Response(null, { status: 204 })
      if (rest !== "/prompt") return undefined
      const body = await request.json()
      sent.resolve(body)
      return json({ data: { id: body.id, sessionID: session.id, type: "user", time, payload: { text: body.text } } })
    },
  })
  await setup.ready
  await waitForHighlightedFrame(setup, (frame) => frame.includes("What happens") && frame.includes("Rendered"))
  const nodes = () => descendants(setup.renderer.root)
  return Object.assign(setup, {
    /** The body of the first prompt sent. */
    sent: sent.promise,
    videos: () => nodes().filter((node) => node instanceof VideoRenderable),
    images: () => nodes().filter((node) => node instanceof ImageRenderable),
    composer: () => nodes().find((node) => node instanceof TextareaRenderable)?.plainText ?? "",
    // Tiles open and decode, and pastes resolve, off the frame clock, so look after each frame until they have. The
    // started renderer draws a frame every tick, and the runner's timeout ends a test whose condition never holds.
    async until(condition: () => boolean) {
      while (!condition()) await new Promise((resolve) => setup.renderer.once("frame", resolve))
    },
    async search(text: string) {
      setup.mockInput.pressKey("p", { ctrl: true })
      await setup.waitFor(() => setup.renderer.currentFocusedRenderable instanceof InputRenderable)
      await setup.mockInput.typeText(text)
      await setup.waitForFrame((frame) => frame.includes(text))
    },
    async palette(command: string) {
      await this.search(command)
      setup.mockInput.pressEnter()
    },
  })
}

test("rich media shows the transcript's media as tiles that open the viewer, and drafts a pasted video as its path", async () => {
  await using app = await openSession(richMedia)
  await app.until(
    () => app.videos().length === transcriptTiles.videos && app.images().length === transcriptTiles.images,
  )

  // The named video's tile sits right under the text naming it, above the tool's tiles.
  const y = app
    .captureCharFrame()
    .split("\n")
    .findIndex((line) => line.includes("Rendered"))
  const tile = app
    .videos()
    .filter((tile) => tile.y > y)
    .toSorted((a, b) => a.y - b.y)[0]!
  await app.mockMouse.click(tile.x + 1, tile.y + 1)
  await app.waitForFrame((frame) => showsHeader(frame, "demo.mp4", "2 of 4"))
  app.mockInput.pressEscape()
  await app.waitForFrame((frame) => !frame.includes("2 of 4"))

  // The palette opens the viewer at the newest item.
  await app.palette("View media")
  await app.waitForFrame((frame) => frame.includes("4 of 4"))
  app.mockInput.pressEscape()
  await app.waitForFrame((frame) => !frame.includes("4 of 4"))

  // The draft's tile plays the pasted file, and sending reads its bytes.
  app.mockInput.pasteBracketedText(videoFixture)
  await app.until(() => app.videos().some((tile) => tile.source === videoFixture))
  expect(app.composer()).toContain("[Video 1]")
  app.mockInput.pressEnter()
  expect((await app.sent).files?.map((file) => file.uri)).toEqual([videoURI])
})

test("with rich media off, the transcript keeps its image previews, and a pasted video path stays text", async () => {
  // At the default low verbosity the tool's previews sit in its collapsed group; medium shows the tool.
  await using app = await openSession({ session: { image_preview: true, verbosity: "medium" } })

  // The previews show without the video tiles' strip and its "+3 more".
  await app.until(() => app.images().length === transcriptTiles.images)
  await app.renderOnce()
  expect(app.captureCharFrame()).not.toContain("more")
  expect(app.videos()).toEqual([])

  // Nor is the transcript's media a gallery: the palette offers no "View media". Settings join the commands once the
  // search applies.
  await app.search("View media")
  const palette = await app.waitForFrame((frame) => frame.includes("Settings ·"))
  expect(palette.match(/View media/g)).toEqual(["View media"])
  app.mockInput.pressEscape()

  app.mockInput.pasteBracketedText(videoFixture)
  await app.until(() => app.composer().includes(videoFixture))
  expect(app.composer()).not.toContain("[Video")
})

test("with rich media on, previews are on unless turned off, as Settings shows", async () => {
  await using app = await openSession({ ...richMedia, session: { image_preview: false } })

  // The setting's row in the Settings dialog, with its value.
  const setting = async (title: string) => {
    await app.palette(title)
    const value = new RegExp(`${title} +(on|off) `)
    return value.exec(await app.waitForFrame((frame) => frame.includes("change ←/→") && value.test(frame)))![1]
  }
  expect(await setting("Image previews")).toBe("on")
  app.mockInput.pressEscape()
  await app.waitForFrame((frame) => !frame.includes("change ←/→"))
  expect(await setting("Transcript images")).toBe("off")
  expect(app.videos()).toEqual([])
  expect(app.images()).toEqual([])

  // Turned on, the transcript's tiles show, with the tool files the store dropped while they were hidden.
  app.mockInput.pressArrow("right")
  await app.until(() => app.images().length === transcriptTiles.images)
  expect(app.config().session?.image_preview).toBe(true)
})

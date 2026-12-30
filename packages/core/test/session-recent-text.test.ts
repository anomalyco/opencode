import { describe, expect, test } from "bun:test"
import fs from "node:fs/promises"
import { fileURLToPath, pathToFileURL } from "node:url"
import { BlobStore } from "@opencode/core/blob-store"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { SessionBlob } from "@opencode/core/session/blob"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionRecentText } from "@opencode/core/session/recent-text"
import { SessionStored } from "@opencode/core/session/stored"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { DateTime, Effect, Stream } from "effect"
import { tempGlobalLayer } from "./fixture/global"
import { testEffect } from "./lib/effect"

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

  test("names the original path of a file attachment instead of naming the stored copy", () => {
    const uri = pathToFileURL("/project/My Photo.png").href
    const location = fileURLToPath(uri)
    const fromUri = SessionStored.User.make({
      id: SessionMessage.ID.make("msg_recent_text_uri"),
      type: "user",
      text: "Here is a file.",
      time: { created: DateTime.makeUnsafe(0) },
      files: [
        {
          uri: `media:${hash}`,
          mime: "image/png",
          name: "My Photo.png",
          source: { type: "uri", uri },
        },
        { uri: `media:${hash}`, mime: "image/png", source: { type: "uri", uri } },
      ],
    })
    expect(SessionRecentText.messageToText(fromUri, (ref) => `/blobs/${SessionStored.refHash(ref)}`)).toBe(
      `[User]: Here is a file.\n[Attached image/png: My Photo.png, from "${location}"]\n[Attached image/png: "${location}"]`,
    )
  })

  test("leaves an inline attachment without a stored ref unnamed", () => {
    const inline = SessionStored.User.make({
      id: SessionMessage.ID.make("msg_recent_text_inline"),
      type: "user",
      text: "Here is a small image.",
      time: { created: DateTime.makeUnsafe(0) },
      files: [{ data: "AQID", mime: "image/png", name: "inline.png", source: { type: "inline" } }],
    })
    expect(SessionRecentText.messageToText(inline, () => `/blobs/${hash}`)).toBe(
      "[User]: Here is a small image.\n[Attached image/png: inline.png]",
    )
  })
})

const blobIt = testEffect(
  AppNodeBuilder.build(LayerNode.group([BlobStore.node, Database.node]), [Global.node.replace(tempGlobalLayer)]),
)

blobIt.effect("SessionBlob.storedPath names an existing stored file and skips a missing one", () =>
  Effect.gen(function* () {
    const blobs = yield* BlobStore.Service
    const bytes = Uint8Array.of(1, 2, 3)
    yield* blobs.write(Stream.make(bytes))
    const ref = SessionStored.ref(BlobStore.Bytes.of(bytes).hash)
    const path = blobs.path(BlobStore.Bytes.of(bytes).hash)
    const storedPath = SessionBlob.storedPath(blobs)
    expect(storedPath(ref)).toBe(path)
    yield* Effect.promise(() => fs.rename(path, `${path}.moved`))
    expect(storedPath(ref)).toBeUndefined()
  }),
)

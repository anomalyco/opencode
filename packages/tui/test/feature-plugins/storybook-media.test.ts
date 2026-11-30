import type { Plugin } from "@opencode/plugin/tui"
import { test } from "bun:test"
import path from "node:path"
import { useTheme } from "../../src/context/theme"
import { mediaStory } from "../../src/feature-plugins/system/storybook/media"
import { tmpdir } from "../fixture/fixture"
import { renderMedia } from "../fixture/media"

// Whether OPENCODE_STORY_MEDIA names the files below, and the item count the story shows.
test.each([
  { set: false, items: "4 items" },
  { set: true, items: "3 items" },
])("lists OPENCODE_STORY_MEDIA's media when the story opens, not when the TUI loads (set: $set)", async (row) => {
  await using temporary = await tmpdir()
  const directory = path.join(temporary.path, "capture")
  const single = path.join(temporary.path, "single.png")
  for (const name of ["b.MOV", "notes.txt", "nested.mp4/inner.mp4"]) await Bun.write(path.join(directory, name), "")
  await Bun.write(single, "")
  const missing = path.join(temporary.path, "missing.mp4")
  const previous = process.env.OPENCODE_STORY_MEDIA
  process.env.OPENCODE_STORY_MEDIA = row.set ? [directory, missing, single, directory].join(path.delimiter) : ""
  try {
    await using story = await renderMedia(() => {
      // Only what the story reads of the plugin context.
      const context = { theme: useTheme(), keymap: { layer: () => {} }, ui: { router: { navigate: () => {} } } }
      return mediaStory.render(context as unknown as Plugin.Context)
    })
    // Set, each media file once, skipping missing paths, other files and subdirectories; otherwise the three test
    // fixtures. Either way, a WebM it can't play.
    await story.until(() => story.frame().includes(`storybook / media · ${row.items}`))
  } finally {
    if (previous === undefined) delete process.env.OPENCODE_STORY_MEDIA
    else process.env.OPENCODE_STORY_MEDIA = previous
  }
})

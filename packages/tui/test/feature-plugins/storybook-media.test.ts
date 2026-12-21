import { expect, test } from "bun:test"
import FastCheck from "fast-check"
import path from "node:path"
import { parseStoryMedia } from "../../src/feature-plugins/system/storybook/media"
import { tmpdir } from "../fixture/fixture"

// The media files each entry names, a directory's in order. `dir/inner.mp4` is a directory.
const names: Record<string, string[]> = {
  ...{ "a.mp4": ["a.mp4"], "B.MOV": ["B.MOV"], "notes.txt": [], "clip.webm": [], "missing.mp4": [] },
  ...{ dir: ["dir/a.mp4", "dir/c.png"], "dir/c.png": ["dir/c.png"], "dir/inner.mp4": ["dir/inner.mp4/x.mp4"] },
}
const files = "a.mp4 B.MOV notes.txt clip.webm dir/a.mp4 dir/c.png dir/readme.md dir/inner.mp4/x.mp4".split(" ")
// Ways to write the same path.
const spellings = [
  (file: string) => file,
  (file: string) => file + path.sep,
  (file: string) => path.relative(process.cwd(), file),
  (file: string) => [path.dirname(file), "x", "..", path.basename(file)].join(path.sep),
]

test("OPENCODE_STORY_MEDIA lists each media file it names once, in order, with a directory's files sorted", async () => {
  await using temporary = await tmpdir()
  for (const file of files) await Bun.write(path.join(temporary.path, file), "")
  const entry = FastCheck.record({ name: FastCheck.constantFrom(...Object.keys(names)), spelling: FastCheck.nat(3) })
  FastCheck.assert(
    FastCheck.property(FastCheck.array(FastCheck.option(entry, { nil: undefined }), { maxLength: 8 }), (entries) => {
      const value = entries.map((it) => (it ? spellings[it.spelling]!(path.join(temporary.path, it.name)) : ""))
      const expected = [...new Set(entries.flatMap((it) => (it ? names[it.name]!.map(path.normalize) : [])))]
      const listed = parseStoryMedia(value.join(path.delimiter)).map((it) => path.relative(temporary.path, it.path!))
      expect(listed).toEqual(expected)
    }),
    { numRuns: 200 },
  )
})

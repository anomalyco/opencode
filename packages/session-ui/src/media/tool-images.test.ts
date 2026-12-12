import { expect, test } from "bun:test"
import { sameToolImages, shownToolImages, toolImageSize } from "./tool-images"

const image = (name: string | undefined, index = 0) => ({ name, callID: "tool_1", index, uri: `media:${index}` })

test("leaves out the tool images a reply of the turn shows instead", () => {
  const images = [image("/work/app/out/shot.png", 0), image("/work/app/out/other.png", 1), image(undefined, 2)]

  expect(shownToolImages(images, [])).toBe(images)
  // Named however the reply spells it; an image with no name can't be matched, so it stays.
  expect(shownToolImages(images, ["out/shot.png"])).toEqual([images[1], images[2]])
})

test("compares tool images by their call, position and file", () => {
  expect(sameToolImages([image("a.png")], [image("a.png")])).toBe(true)
  expect(sameToolImages([image("a.png")], [image("a.png", 1)])).toBe(false)
  expect(sameToolImages([image("a.png")], [])).toBe(false)
})

test.each([
  ["small", "out/shot.png", ["out/shot.png"], undefined],
  ["large", "out/shot.png", [], "large"],
  ["named", "/work/app/out/shot.png", ["out/shot.png"], "named"],
  ["named", "/work/app/out/other.png", ["out/shot.png"], undefined],
  ["named", undefined, ["out/shot.png"], undefined],
] as const)("a tool image with strip %s and name %s stands %s", (strip, name, promoted, size) => {
  expect(toolImageSize(name, strip, promoted)).toBe(size)
})

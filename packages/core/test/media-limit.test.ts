import { describe, expect, test } from "bun:test"
import { Media, Message } from "@opencode/ai/effect"
import { MediaLimit } from "../src/session/media-limit.js"
import { boundMedia, countMedia, totalMediaBytes } from "../src/session/model-request.js"

describe("MediaLimit.parseMediaCountLimit", () => {
  test("extracts media kind and numeric cap across provider wordings", () => {
    const cases: ReadonlyArray<readonly [string, ReadonlyArray<MediaLimit.MediaKind>, number | undefined]> = [
      ["Invalid data for image - reason too many images in request (max 32)", ["image"], 32],
      ["Too many images in request: 35 > 30", ["image"], 30],
      ["[invalid_request_error] request contains 52 images, exceeding the maximum of 50 allowed per request", ["image"], 50],
      ["Total number of images exceeds the maximum allowed of 20.", ["image"], 20],
      ["At most 8 image(s) may be provided in one prompt.", ["image"], 8],
      ["[invalid_parameter] Image count exceeds limit: 101 (max: 100)", ["image"], 100],
      ["Exceeded maximum number of images (50) allowed in the request.", ["image"], 50],
      [".messages[24]: Too many images: max 600 images per request, got 601", ["image"], 600],
      ["The request failed because the number of the input image (54) exceeds the limit (50).", ["image"], 50],
      ["This turn adds 111 images; this model takes at most 4 new images per turn.", ["image"], 4],
      ["At most 8 images per request (MAX_IMAGES).", ["image"], 8],
      ["Too many PDFs in request: 6 > 3", ["pdf"], 3],
      ["[too_many_videos] A request may include one video, earlier messages included.", ["video"], 1],
      ["Request contains too many images", ["image"], undefined],
      ["too much media", ["image", "pdf", "video", "audio"], undefined],
    ]
    for (const [message, kinds, max] of cases) {
      expect(MediaLimit.parseMediaCountLimit(message)).toEqual({ kinds, max })
    }
  })

  test("applies count hysteresis so following turns keep a stable trimmed prefix", () => {
    const img = (n: number) =>
      Message.user({ type: "media", media: Media.base64("AAAA", "image/png"), filename: `${n}.png` })
    const removed = (msgs: ReturnType<typeof boundMedia>) =>
      msgs.filter((m) => m.content[0]?.type === "text").length
    const overrides: MediaLimit.Bounds = { counts: { image: { trigger: 4, target: 3 } } }

    const five = Array.from({ length: 5 }, (_, i) => img(i))
    expect(removed(boundMedia(five, overrides))).toBe(2)
    expect(countMedia(boundMedia(five, overrides)).image).toBe(3)

    // Adding a 6th image leaves 4 retained (<= trigger 4), so the removed prefix does not move.
    const six = [...five, img(5)]
    expect(removed(boundMedia(six, overrides))).toBe(2)
    expect(countMedia(boundMedia(six, overrides)).image).toBe(4)

    // A 7th image crosses trigger 4 and trims down to target 3.
    const seven = [...six, img(6)]
    expect(removed(boundMedia(seven, overrides))).toBe(4)
    expect(countMedia(boundMedia(seven, overrides)).image).toBe(3)
  })

  test("totalBytes drops a single oversized file while keeping a smaller follow-up file", () => {
    const huge = Message.user({ type: "media", media: Media.base64("a".repeat(1000), "application/pdf"), filename: "big.pdf" })
    const small = Message.user({ type: "media", media: Media.base64("a".repeat(100), "image/png"), filename: "small.png" })
    const overrides: MediaLimit.Bounds = { totalBytes: { trigger: 999, target: 499 } }

    const first = boundMedia([huge], overrides)
    expect(totalMediaBytes(first)).toBe(0)
    expect(first[0]?.content[0]).toMatchObject({ type: "text", text: expect.stringContaining("PDF was removed") })

    const second = boundMedia([huge, small], overrides)
    expect(second[0]?.content[0]).toMatchObject({ type: "text" })
    expect(second[1]).toBe(small)
    expect(totalMediaBytes(second)).toBe(100)
  })
})
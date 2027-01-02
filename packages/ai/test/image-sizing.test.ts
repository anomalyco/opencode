import { describe, expect, test } from "bun:test"
import { Effect, Schema } from "effect"
import { Media } from "../src/media.js"
import { ImageSizing } from "../src/protocols/utils/image-sizing.js"
import { MediaProtocol } from "../src/route/media-protocol.js"

const GPT_IMAGE_2 = { multiple: 16, maxEdge: 3840, minPixels: 655_360, maxPixels: 8_294_400, maxRatio: 3 }
const ROUTE = MediaProtocol.identity({ id: "test-images", name: "Test Images", provider: "test" })
const STANDARD = [
  { width: 1024, height: 1024 },
  { width: 1536, height: 1024 },
  { width: 1024, height: 1536 },
]

describe("ImageSizing", () => {
  test("fits an aspect ratio at a resolution tier", () => {
    expect(ImageSizing.fit({}, { multiple: 16 })).toEqual({ width: 1024, height: 1024 })
    expect(ImageSizing.fit({ aspect: "16:9" }, GPT_IMAGE_2)).toEqual({ width: 1360, height: 768 })
    expect(ImageSizing.fit({ aspect: "9:16", resolution: "2K" }, GPT_IMAGE_2)).toEqual({ width: 1536, height: 2736 })
    expect(ImageSizing.fit({ aspect: "1:1", resolution: "0.5K" }, { multiple: 16 })).toEqual({
      width: 512,
      height: 512,
    })
  })

  test("stays within the provider's limits", () => {
    expect(ImageSizing.fit({ aspect: "16:9", resolution: "4K" }, GPT_IMAGE_2)).toEqual({ width: 3840, height: 2160 })
    expect(ImageSizing.fit({ aspect: "1:1", resolution: "4K" }, GPT_IMAGE_2)).toEqual({ width: 2880, height: 2880 })
    expect(ImageSizing.fit({ aspect: "1:1", resolution: "0.5K" }, GPT_IMAGE_2)).toEqual({ width: 816, height: 816 })
    expect(ImageSizing.fit({ aspect: "4:1" }, GPT_IMAGE_2)).toEqual({ width: 1776, height: 592 })
    expect(ImageSizing.fit({ aspect: "16:9", resolution: "2K" }, { multiple: 16, maxPixels: 2048 * 2048 })).toEqual({
      width: 2720,
      height: 1536,
    })
    expect(ImageSizing.fit({ aspect: "16:9" }, { multiple: 32, minEdge: 1024, maxEdge: 2048 })).toEqual({
      width: 1824,
      height: 1024,
    })
  })

  test("repairs grid-snapped sizes that would cross maxRatio", () => {
    expect(ImageSizing.fit({ aspect: "1:3", resolution: "1.5K" }, GPT_IMAGE_2)).toEqual({ width: 896, height: 2656 })
    expect(ImageSizing.fit({ aspect: "3:1", resolution: "1.5K" }, GPT_IMAGE_2)).toEqual({ width: 2656, height: 896 })

    const aspects = [
      "1:1",
      "16:9",
      "9:16",
      "4:3",
      "3:4",
      "3:2",
      "2:3",
      "21:9",
      "9:21",
      "1:3",
      "3:1",
      "4:1",
      "1:4",
      "10:1",
      "1:10",
      "2.99:1",
      "1:2.99",
      "3.01:1",
      "1:3.01",
    ]
    const resolutions = [undefined, "0.25K", "0.5K", "0.75K", "1K", "1.25K", "1.5K", "2K", "3K", "4K", "8K"]
    for (const aspect of aspects) {
      for (const resolution of resolutions) {
        const size = ImageSizing.fit({ aspect, resolution }, GPT_IMAGE_2)
        expect(size.width % 16).toBe(0)
        expect(size.height % 16).toBe(0)
        expect(Math.max(size.width, size.height)).toBeLessThanOrEqual(GPT_IMAGE_2.maxEdge)
        expect(size.width * size.height).toBeGreaterThanOrEqual(GPT_IMAGE_2.minPixels)
        expect(size.width * size.height).toBeLessThanOrEqual(GPT_IMAGE_2.maxPixels)
        expect(Math.max(size.width, size.height) / Math.min(size.width, size.height)).toBeLessThanOrEqual(
          GPT_IMAGE_2.maxRatio,
        )
      }
    }
  })

  test("handles adversarial maxRatio, pixel, and invalid-limit combinations", () => {
    const capped = ImageSizing.fit({ aspect: "1:10" }, { multiple: 16, maxPixels: 500_000, maxRatio: 3 })
    expect(capped.width % 16).toBe(0)
    expect(capped.height % 16).toBe(0)
    expect(capped.width * capped.height).toBeLessThanOrEqual(500_000)
    expect(Math.max(capped.width, capped.height) / Math.min(capped.width, capped.height)).toBeLessThanOrEqual(3)

    expect(ImageSizing.fit({ aspect: "1:20" }, { multiple: 16, maxPixels: 3500, maxRatio: 10 })).toEqual({
      width: 16,
      height: 160,
    })

    expect(
      ImageSizing.fit({ aspect: "1:3" }, { multiple: 16, minPixels: 100_000, maxPixels: 105_000, maxRatio: 2.5 }),
    ).toEqual({ width: 208, height: 496 })

    for (const maxRatio of [1.4, 2.5]) {
      for (const aspect of ["1:5", "5:1", `1:${maxRatio}`, `${maxRatio}:1`]) {
        for (const resolution of ["0.5K", "1K", "1.5K", "2K"]) {
          const limits = { multiple: 16, maxEdge: 3840, minPixels: 655_360, maxPixels: 8_294_400, maxRatio }
          const size = ImageSizing.fit({ aspect, resolution }, limits)
          expect(size.width % 16).toBe(0)
          expect(size.height % 16).toBe(0)
          expect(size.width * size.height).toBeGreaterThanOrEqual(limits.minPixels)
          expect(size.width * size.height).toBeLessThanOrEqual(limits.maxPixels)
          expect(Math.max(size.width, size.height) / Math.min(size.width, size.height)).toBeLessThanOrEqual(maxRatio)
        }
      }
    }

    expect(ImageSizing.fit({ aspect: "4:1" }, { multiple: 16, maxRatio: 0.5 })).toEqual({ width: 2048, height: 512 })
    expect(ImageSizing.fit({ aspect: "4:1" }, { multiple: 16, maxRatio: Number.NaN })).toEqual({
      width: 2048,
      height: 512,
    })
  })

  test("rejects degenerate aspect ratios and resolution tiers without NaN", () => {
    const overflowAspect = `${"9".repeat(310)}:1`
    const badAspects = [
      "0:0",
      "0:1",
      "1:0",
      "0.0:1",
      "1:0.0",
      "-1:2",
      "1:-2",
      "-1:-2",
      "1.5:0",
      "abc",
      "16:9:4",
      "NaN:1",
      overflowAspect,
    ]
    for (const aspect of badAspects) {
      expect(ImageSizing.parseAspect(aspect)).toBeUndefined()
      expect(ImageSizing.fit({ aspect }, GPT_IMAGE_2)).toEqual({ width: 1024, height: 1024 })
      expect(ImageSizing.nearest({ aspect }, STANDARD)).toEqual({ width: 1024, height: 1024 })
      const error = Effect.runSync(Effect.flip(ImageSizing.exact(ROUTE, { aspect }, GPT_IMAGE_2)))
      expect(error.reason._tag).toBe("Unsupported")
    }

    const overflowResolution = `1${"0".repeat(200)}K`
    const badResolutions = ["0K", "0.0k", "-1K", "NaNK", "abc", overflowResolution]
    for (const resolution of badResolutions) {
      expect(ImageSizing.tier(resolution)).toBeUndefined()
      expect(ImageSizing.fit({ resolution }, GPT_IMAGE_2)).toEqual({ width: 1024, height: 1024 })
      expect(ImageSizing.nearest({ resolution }, STANDARD)).toEqual({ width: 1024, height: 1024 })
      const error = Effect.runSync(Effect.flip(ImageSizing.exact(ROUTE, { resolution }, GPT_IMAGE_2)))
      expect(error.reason._tag).toBe("Unsupported")
    }
  })

  test("validates Media.AspectRatio boundaries", () => {
    const decode = Schema.decodeUnknownSync(Media.AspectRatio)
    expect(decode("16:9")).toBe("16:9")
    expect(decode("1.5:1")).toBe("1.5:1")
    expect(decode("1:1")).toBe("1:1")

    const invalid: ReadonlyArray<unknown> = [
      "0:0",
      "0:1",
      "1:0",
      "0.0:1",
      "1:0.0",
      "-1:2",
      "1:-2",
      "1.5:0",
      "abc",
      "16:9:4",
      "NaN:1",
      `${"9".repeat(310)}:1`,
      `1:${"9".repeat(310)}`,
      `${"9".repeat(310)}:${"9".repeat(310)}`,
      16,
    ]
    for (const value of invalid) {
      expect(() => decode(value)).toThrow()
    }
  })

  test("picks the nearest listed size by aspect, then by pixel count", () => {
    expect(ImageSizing.nearest({ aspect: "16:9" }, STANDARD)).toEqual({ width: 1536, height: 1024 })
    expect(ImageSizing.nearest({ aspect: "3:4" }, STANDARD)).toEqual({ width: 1024, height: 1536 })
    expect(
      ImageSizing.nearest(
        { resolution: "0.5K" },
        [256, 512, 1024].map((edge) => ({ width: edge, height: edge })),
      ),
    ).toEqual({ width: 512, height: 512 })
  })
})

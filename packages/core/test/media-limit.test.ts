import { describe, expect, test } from "bun:test"
import { Media, Message } from "@opencode/ai/effect"
import { Effect } from "effect"
import { MediaLimit } from "../src/session/media-limit.js"
import { boundMedia, measureMedia } from "../src/session/model-request.js"
import type { SessionRunnerModel } from "../src/session/runner/model.js"
import { SessionSchema } from "../src/session/schema.js"

describe("MediaLimit.parseMediaCountLimit", () => {
  test("extracts media kind and numeric cap across provider wordings", () => {
    const cases: ReadonlyArray<readonly [string, ReadonlyArray<MediaLimit.MediaKind>, number | undefined]> = [
      ["Invalid data for image - reason too many images in request (max 32)", ["image"], 32],
      ["Too many images in request: 35 > 30", ["image"], 30],
      [
        "[invalid_request_error] request contains 52 images, exceeding the maximum of 50 allowed per request",
        ["image"],
        50,
      ],
      ["Total number of images exceeds the maximum allowed of 20.", ["image"], 20],
      ["too many images: maximum allowed for model gemini-4-neon is 10, got 12", ["image"], 10],
      ["At most 8 image(s) may be provided in one prompt.", ["image"], 8],
      ["[invalid_parameter] Image count exceeds limit: 101 (max: 100)", ["image"], 100],
      ["Exceeded maximum number of images (50) allowed in the request.", ["image"], 50],
      [".messages[24]: Too many images: max 600 images per request, got 601", ["image"], 600],
      ["The request failed because the number of the input image (54) exceeds the limit (50).", ["image"], 50],
      ["This turn adds 111 images; this model takes at most 4 new images per turn.", ["image"], 4],
      ["At most 8 images per request (MAX_IMAGES).", ["image"], 8],
      ["Too many PDFs in request: 6 > 3", ["pdf"], 3],
      ["[too_many_videos] A request may include one video, earlier messages included.", ["video"], 1],
      ["Too much media: 0 document pages + 102 images > 100", ["pdf", "image"], 100],
      ["too many images and documents: 104 + 1 > 100", ["pdf", "image"], 100],
      ["Too many images in request. Max is 10.", ["image"], 10],
      ["Too many images<h1>413</h1>", ["image"], undefined],
      ["Request contains too many images", ["image"], undefined],
      ["too much media", ["image", "pdf", "video", "audio"], undefined],
      ["zai-org/GLM-5.3 is not a multimodal model", ["image", "pdf", "video", "audio"], 0],
      ["This model does not support images.", ["image"], 0],
      ["model does not support image(s) input", ["image"], 0],
      ["400 multimodal input is not supported by this chat renderer", ["image", "pdf", "video", "audio"], 0],
    ]
    for (const [message, kinds, max] of cases) {
      expect(MediaLimit.parseMediaCountLimit(message)).toEqual({ kinds, max })
    }
  })

  test("applies count hysteresis so following turns keep a stable trimmed prefix", () => {
    const img = (n: number) =>
      Message.user({ type: "media", media: Media.base64("AAAA", "image/png"), filename: `${n}.png` })
    const removed = (msgs: ReturnType<typeof boundMedia>) => msgs.filter((m) => m.content[0]?.type === "text").length
    const overrides: MediaLimit.Bounds = { counts: { image: { trigger: 4, target: 3 } } }

    const five = Array.from({ length: 5 }, (_, i) => img(i))
    expect(removed(boundMedia(five, overrides))).toBe(2)
    expect(measureMedia(boundMedia(five, overrides)).counts.image).toBe(3)

    // Adding a 6th image leaves 4 retained (<= trigger 4), so the removed prefix does not move.
    const six = [...five, img(5)]
    expect(removed(boundMedia(six, overrides))).toBe(2)
    expect(measureMedia(boundMedia(six, overrides)).counts.image).toBe(4)

    // A 7th image crosses trigger 4 and trims down to target 3.
    const seven = [...six, img(6)]
    expect(removed(boundMedia(seven, overrides))).toBe(4)
    expect(measureMedia(boundMedia(seven, overrides)).counts.image).toBe(3)
  })

  test("remote images count toward image limits but not inline byte limits", () => {
    const url = Message.user({
      type: "media",
      media: Media.url("https://example.com/a.png", { mediaType: "image/png" }),
    })
    const ref = Message.user({ type: "media", media: Media.ref("openai", "file-1", "image/png") })
    const first = Message.user({ type: "media", media: Media.base64("AAAA", "image/png") })
    const last = Message.user({ type: "media", media: Media.base64("BBBB", "image/png") })
    const messages = [url, ref, first, last]

    const bytes = boundMedia(messages, { totalBytes: { trigger: 7, target: 4 } })
    expect(bytes[0]).toBe(url)
    expect(bytes[1]).toBe(ref)
    expect(bytes[2]?.content[0]?.type).toBe("text")
    expect(bytes[3]).toBe(last)

    const count = boundMedia(messages, { counts: { image: { trigger: 3, target: 2 } } })
    expect(count[0]?.content[0]?.type).toBe("text")
    expect(count[1]?.content[0]?.type).toBe("text")
    expect(count.slice(2)).toEqual([first, last])
  })

  test("totalBytes drops a single oversized file while keeping a smaller follow-up file", () => {
    const huge = Message.user({
      type: "media",
      media: Media.base64("a".repeat(1000), "application/pdf"),
      filename: "big.pdf",
    })
    const small = Message.user({
      type: "media",
      media: Media.base64("a".repeat(100), "image/png"),
      filename: "small.png",
    })
    const overrides: MediaLimit.Bounds = { totalBytes: { trigger: 999, target: 499 } }

    const first = boundMedia([huge], overrides)
    expect(measureMedia(first).bytes).toBe(0)
    expect(first[0]?.content[0]).toMatchObject({ type: "text", text: expect.stringContaining("PDF was removed") })

    const second = boundMedia([huge, small], overrides)
    expect(second[0]?.content[0]).toMatchObject({ type: "text" })
    expect(second[1]).toBe(small)
    expect(measureMedia(second).bytes).toBe(100)
  })

  test("totalBytes trims to the target even within a batch the model has not seen", () => {
    const image = () => Message.user({ type: "media", media: Media.base64("a".repeat(100), "image/png") })
    const messages = [image(), Message.assistant("next"), image(), image(), image()]
    const result = boundMedia(messages, { totalBytes: { trigger: 399, target: 199 } })
    expect(measureMedia(result).bytes).toBe(100)
  })

  test("shares explicit request caps across the route, while keeping unnumbered halving and per-turn caps per session", () => {
    const resolved = {
      ref: { providerID: "gateway", id: "vision" },
      model: { api: { baseURL: "https://gateway.test/v1" } },
    } as unknown as SessionRunnerModel.Resolved
    const s1 = SessionSchema.ID.make("ses_media_1")
    const s2 = SessionSchema.ID.make("ses_media_2")

    Effect.runSync(
      Effect.gen(function* () {
        const limits = yield* MediaLimit.Service
        // Unnumbered rejection halves only for s1 and clears on compaction.
        expect(
          limits.recordCountFailure(s1, resolved, "Request contains too many images", {
            image: 10,
            pdf: 0,
            video: 0,
            audio: 0,
          }),
        ).toBe(true)
        expect(limits.bounds(s1, resolved)?.counts?.image).toEqual({ trigger: 5, target: 3 })
        expect(limits.bounds(s2, resolved)).toBeUndefined()

        // Explicit per-turn cap also stays scoped to s1.
        expect(
          limits.recordCountFailure(s1, resolved, "this model takes at most 4 new images per turn", {
            image: 5,
            pdf: 0,
            video: 0,
            audio: 0,
          }),
        ).toBe(true)
        expect(limits.bounds(s1, resolved)?.counts?.image).toEqual({ trigger: 4, target: 3 })
        expect(limits.bounds(s2, resolved)).toBeUndefined()

        limits.clearSession(s1)
        expect(limits.bounds(s1, resolved)).toBeUndefined()

        // Explicit per-message cap stays scoped to (session, route) and does not leak across models.
        const otherModel = {
          ref: { providerID: "other", id: "vision-2" },
          model: { api: { baseURL: "https://other.test/v1" } },
        } as unknown as SessionRunnerModel.Resolved
        expect(
          limits.recordCountFailure(s1, resolved, "at most 2 images per message", {
            image: 3,
            pdf: 0,
            video: 0,
            audio: 0,
          }),
        ).toBe(true)
        expect(limits.bounds(s1, resolved)?.counts?.image).toEqual({ trigger: 2, target: 1 })
        expect(limits.bounds(s1, otherModel)).toBeUndefined()
        limits.clearSession(s1)

        // Explicit per-request cap is shared across both sessions on the route; an in-flight second session
        // that sent 33 images retries against 32 instead of double-halving to 16.
        expect(
          limits.recordCountFailure(s1, resolved, "too many images in request (max 32)", {
            image: 33,
            pdf: 0,
            video: 0,
            audio: 0,
          }),
        ).toBe(true)
        expect(
          limits.recordCountFailure(s2, resolved, "too many images in request (max 32)", {
            image: 33,
            pdf: 0,
            video: 0,
            audio: 0,
          }),
        ).toBe(true)
        expect(limits.bounds(s2, resolved)?.counts?.image).toEqual({ trigger: 32, target: 24 })
        limits.clearSession(s1)
        expect(limits.bounds(s1, resolved)?.counts?.image).toEqual({ trigger: 32, target: 24 })

        // A route that rejects images outright learns a zero cap shared across sessions.
        const textOnly = {
          ref: { providerID: "gateway", id: "text-only" },
          model: { api: { baseURL: "https://gateway.test/v1" } },
        } as unknown as SessionRunnerModel.Resolved
        expect(
          limits.recordCountFailure(s2, textOnly, "This model does not support images.", {
            image: 1,
            pdf: 0,
            video: 0,
            audio: 0,
          }),
        ).toBe(true)
        expect(limits.bounds(s1, textOnly)?.counts?.image).toEqual({ trigger: 0, target: 0 })
        const image = Message.user({ type: "media", media: Media.base64("AAAA", "image/png") })
        expect(measureMedia(boundMedia([image], limits.bounds(s1, textOnly))).counts.image).toBe(0)

        // Session payload byte caps are also scoped per route so switching models clears them immediately.
        expect(limits.recordPayloadFailure(s1, resolved, 1000)).toBe(true)
        expect(limits.bounds(s1, resolved)?.totalBytes).toEqual({ trigger: 999, target: 499 })
        expect(limits.bounds(s1, otherModel)).toBeUndefined()
      }).pipe(Effect.provide(MediaLimit.layer)),
    )
  })
})

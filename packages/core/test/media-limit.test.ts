import { describe, expect, test } from "bun:test"
import { AIError, HttpContext, Media, Message, ToolResultPart } from "@opencode/ai/effect"
import { Effect } from "effect"
import { MediaLimit } from "../src/session/media-limit.js"
import { boundMedia, measureMedia, singlePdf } from "../src/session/model-request.js"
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
    ]
    for (const [message, kinds, max] of cases) {
      expect(MediaLimit.parseMediaCountLimit(message)).toEqual({ kinds, max })
    }
  })

  test("only matches PDF validation failures from 400 and 422 responses", () => {
    const matches = (status: number, message: string) =>
      MediaLimit.isPdfRejection(
        new AIError({
          reason: new AIError.InvalidRequest({
            message,
            http: new HttpContext({ url: "https://example.com", status, headers: {} }),
          }),
        }),
      )
    expect(matches(400, "PDF document with 157 pages exceeds maximum of 100 pages.")).toBe(true)
    expect(matches(400, "model does not support structured outputs")).toBe(false)
    expect(matches(400, "too many images, max 100")).toBe(false)
    expect(matches(503, "The PDF specified was not valid.")).toBe(false)
  })

  test("matches PDF validation reported only in a provider body or in a stream error", () => {
    const matches = (reason: ConstructorParameters<typeof AIError.InvalidRequest>[0]) =>
      MediaLimit.isPdfRejection(new AIError({ reason: new AIError.InvalidRequest(reason) }))
    const message = "The PDF specified was not valid."
    const body = JSON.stringify({ error: { type: "invalid_request_error", message } })
    const http = new HttpContext({ url: "https://example.com", status: 400, headers: {} })
    expect(matches({ message: "invalid_request_error", body, http })).toBe(true)
    expect(matches({ message, body })).toBe(true)
    expect(matches({ message, body, http: new HttpContext({ ...http, status: 200 }) })).toBe(true)
    expect(matches({ message, http: new HttpContext({ ...http, status: 200 }) })).toBe(false)
    expect(matches({ message })).toBe(false)
    expect(matches({ message: "unknown parameter", body: "unknown parameter", http })).toBe(false)
    expect(matches({ message, body, http: new HttpContext({ ...http, status: 503 }) })).toBe(false)
    expect(
      MediaLimit.isPdfRejection(new AIError({ reason: new AIError.Provider({ message, body, problem: "internal" }) })),
    ).toBe(false)
  })

  test("recognizes PDF validation in a WebSocket error after a successful upgrade", () => {
    const message = "The PDF specified was not valid."
    const body = JSON.stringify({ type: "error", code: "invalid_request_error", message })
    const matches = (status: number, raw: string | undefined) =>
      MediaLimit.isPdfRejection(
        new AIError({
          reason: new AIError.InvalidRequest({
            message,
            body: raw,
            http: new HttpContext({ url: "wss://example.com", status, headers: {} }),
          }),
        }),
      )
    expect(matches(101, body)).toBe(true)
    expect(matches(101, undefined)).toBe(false)
    expect(matches(103, body)).toBe(false)
    expect(matches(302, body)).toBe(false)
  })

  test("identifies one rejected PDF repeated in inline parts", () => {
    const inline = Message.user({ type: "media", media: Media.base64("AAAA", "application/pdf") })
    const duplicate = Message.user({ type: "media", media: Media.bytes(new Uint8Array([0, 0, 0]), "application/pdf") })
    const distinct = Message.user({ type: "media", media: Media.base64("BBBB", "application/pdf") })
    const remote = Message.user({ type: "media", media: Media.ref("openai", "file-1", "application/pdf") })
    const hash = singlePdf([inline])
    expect(hash).toBeDefined()
    expect(singlePdf([inline, duplicate])).toBe(hash)
    expect(singlePdf([inline, duplicate, distinct])).toBeUndefined()
    expect(singlePdf([inline, duplicate, remote])).toBeUndefined()
    const tool = (uri: string) =>
      Message.tool(
        ToolResultPart.make({
          id: "read-pdf",
          name: "read",
          result: { type: "content", value: [{ type: "file", mime: "application/pdf", uri }] },
        }),
      )
    expect(singlePdf([inline, tool("data:application/pdf;base64,AAAA")])).toBe(hash)
    expect(singlePdf([inline, tool("data:application/pdf;base64,BBBB")])).toBeUndefined()
    expect(singlePdf([inline, tool("https://example.com/report.pdf")])).toBeUndefined()
    expect(measureMedia(boundMedia([inline, duplicate], { rejectedPdfs: new Set([hash!]) })).counts.pdf).toBe(0)
  })

  test("does not blame an inline PDF when a second document could have caused the rejection", () => {
    const inline = Message.user({ type: "media", media: Media.base64("AAAA", "application/pdf") })
    const remote = Message.user({ type: "media", media: Media.ref("openai", "file-1", "application/pdf") })
    expect(singlePdf([inline, remote])).toBeUndefined()
    expect(singlePdf([remote])).toBeUndefined()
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

  test("clears learned media caps but keeps rejected PDFs scoped to the session and route", () => {
    const resolved = {
      ref: { providerID: "gateway", id: "pdf" },
      model: { api: { baseURL: "https://gateway.test/v1" } },
    } as unknown as SessionRunnerModel.Resolved
    const other = SessionSchema.ID.make("ses_other")
    const session = SessionSchema.ID.make("ses_pdf")
    Effect.runSync(
      Effect.gen(function* () {
        const limits = yield* MediaLimit.Service
        expect(limits.rejectPdf(session, resolved, "hash")).toBe(true)
        expect(limits.recordPayloadFailure(session, resolved, 100)).toBe(true)
        expect(
          limits.recordCountFailure(session, resolved, "at most 2 images per turn", {
            image: 3,
            pdf: 0,
            audio: 0,
            video: 0,
          }),
        ).toBe(true)
        limits.clearSession(session)
        expect(limits.bounds(session, resolved)?.rejectedPdfs).toEqual(new Set(["hash"]))
        expect(limits.bounds(session, resolved)?.totalBytes).toBeUndefined()
        expect(limits.bounds(session, resolved)?.counts).toBeUndefined()
        expect(limits.bounds(other, resolved)).toBeUndefined()
        expect(limits.rejectPdf(session, resolved, "hash")).toBe(false)
        expect(
          limits.bounds(session, {
            ...resolved,
            model: { ...resolved.model, api: { ...resolved.model.api, baseURL: "https://other.test/v1" } },
          }),
        ).toBeUndefined()
      }).pipe(Effect.provide(MediaLimit.layer)),
    )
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

        // Session payload byte caps are also scoped per route so switching models clears them immediately.
        expect(limits.recordPayloadFailure(s1, resolved, 1000)).toBe(true)
        expect(limits.bounds(s1, resolved)?.totalBytes).toEqual({ trigger: 999, target: 499 })
        expect(limits.bounds(s1, otherModel)).toBeUndefined()
      }).pipe(Effect.provide(MediaLimit.layer)),
    )
  })
})

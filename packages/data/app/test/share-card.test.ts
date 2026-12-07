import { describe, expect, test } from "bun:test"
import { defaultShareOptions, drawShareCard, type ShareOptions } from "../src/share/card"
import { modelSpeedCard } from "../src/share/sections"

// Bun has no canvas: the card draws onto a stand-in that keeps the text it's given. OpenMono is monospaced, 0.6em a
// character, so the headline wraps as it does on the real canvas. The lockup is drawn as a Path2D.
globalThis.Path2D ??= class {} as typeof Path2D

function drawnText(draft: NonNullable<ReturnType<typeof modelSpeedCard>>, options: Partial<ShareOptions>) {
  const texts: string[] = []
  const state: Record<string | symbol, unknown> = { font: "" }
  const ctx = new Proxy(state, {
    get: (target, key) => {
      if (key === "fillText") return (text: string) => texts.push(text)
      if (key === "measureText")
        return (text: string) => ({ width: [...text].length * 0.6 * Number(/(\d+)px/.exec(String(target.font))?.[1]) })
      if (key in target) return target[key]
      return () => undefined
    },
    set: (target, key, value) => {
      target[key] = value
      return true
    },
  }) as unknown as CanvasRenderingContext2D
  drawShareCard(ctx, { ...draft, updatedAt: null, url: "opencode.ai/data" }, { ...defaultShareOptions, ...options }, 99)
  return texts
}

const speed = Array.from({ length: 12 }, (_, index) => ({
  model: `model-${index + 1}`,
  provider: "openai",
  author: "OpenAI",
  name: `Model ${index + 1}`,
  openWeights: false,
  tps: 260 - index * 10,
  ttfbMs: 400 + index * 150,
  requests: 1_000_000,
}))

describe("ranked share cards", () => {
  test("the Model Speed card shows its whole top ten at 4:5", () => {
    const ranks = Array.from({ length: 10 }, (_, index) => String(index + 1).padStart(2, "0"))
    const layouts = ["headline", "number", "chart"] as const
    const metrics = ["tps", "ttft"] as const
    const drawn = metrics.flatMap((metric) =>
      layouts.map((layout) => ({
        metric,
        layout,
        ranks: drawnText(modelSpeedCard("en", speed, metric)!, { size: "4:5", layout }).filter((text) =>
          /^\d\d$/.test(text),
        ),
      })),
    )
    expect(drawn).toEqual(metrics.flatMap((metric) => layouts.map((layout) => ({ metric, layout, ranks }))))
  })
})

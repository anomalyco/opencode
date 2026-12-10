import { describe, expect, test } from "bun:test"
import {
  effortScale,
  makerOf,
  movePreset,
  offerOf,
  offerQuery,
  payerOf,
  accountOf,
  boltsOf,
  sameModels,
  samePreset,
  speedFor,
  speedQuery,
  stepEffort,
  toggleSpeed,
  type Preset,
} from "./presets"

const preset = (modelID: string, rest: Partial<Preset> = {}): Preset => ({ providerID: "anthropic", modelID, ...rest })

describe("presets", () => {
  test("a preset is its model, effort and speed together", () => {
    expect(samePreset(preset("opus", { variant: "high" }), preset("opus", { variant: "high" }))).toBe(true)
    expect(samePreset(preset("opus", { variant: "high" }), preset("opus", { variant: "max" }))).toBe(false)
    expect(samePreset(preset("opus"), preset("opus", { speed: "fast" }))).toBe(false)
    expect(samePreset(preset("opus"), { ...preset("opus"), providerID: "opencode" })).toBe(false)
    expect(samePreset(preset("opus"), undefined)).toBe(false)
  })

  test("a model is on offer while it is free or priced below its regular price", () => {
    const model = (id: string, input: number, promotion?: { factor: number; until: string }) => ({
      provider: { id },
      cost: { input },
      promotion,
    })

    expect(offerOf(model("opencode", 0))).toEqual({ free: true, off: 1 })
    expect(offerOf(model("openai", 6, { factor: 0.5, until: "2027-03-01" }))).toEqual({
      free: false,
      off: 0.5,
      until: "2027-03-01",
    })
    expect(offerOf(model("opencode-go", 1, { factor: 0, until: "2026-12-14" }))).toEqual({
      free: true,
      off: 1,
      until: "2026-12-14",
    })
    expect(offerOf(model("openai", 6))).toBeUndefined()
    // A paid model at 0 elsewhere is a model without a price, not an offer.
    expect(offerOf(model("acme", 0))).toBeUndefined()
  })

  test("a search can ask for what's on offer, alone or with a model's name", () => {
    expect(offerQuery("free")).toEqual({ offers: "free", text: "" })
    expect(offerQuery("gpt deals")).toEqual({ offers: "any", text: "gpt" })
    expect(offerQuery("glm")).toEqual({ offers: undefined, text: "glm" })
  })

  test("a search can ask for a speed by name, alone or with a model's name", () => {
    expect(speedQuery("fast")).toEqual({ speeds: ["fast", "priority"], text: "" })
    expect(speedQuery("Sol  Ultra Fast")).toEqual({ speeds: ["ultrafast"], text: "sol" })
    expect(speedQuery("gpt flex")).toEqual({ speeds: ["flex"], text: "gpt" })
    expect(speedQuery("flash")).toEqual({ speeds: undefined, text: "flash" })
    // A word still being typed counts from three letters.
    expect(speedQuery("sol ultr")).toEqual({ speeds: ["ultrafast"], text: "sol" })
    expect(speedQuery("ultra fa")).toEqual({ speeds: ["ultrafast"], text: "" })
    expect(speedQuery("fl")).toEqual({ speeds: undefined, text: "fl" })
  })

  test("a speed search turns on the model's own name for it, and the toggle the cheapest faster speed", () => {
    const gpt = [
      { id: "flex", faster: false, factor: 0.5 },
      { id: "ultrafast", faster: true, factor: 6 },
      { id: "fast", faster: true, factor: 2 },
    ]

    const nova = [{ id: "priority", faster: true }]

    expect(speedFor(["fast", "priority"], gpt)).toBe("fast")
    expect(speedFor(["fast", "priority"], nova)).toBe("priority")
    expect(speedFor(["standby"], gpt)).toBeUndefined()
    expect(toggleSpeed(gpt)).toBe("fast")
    expect(toggleSpeed([{ id: "flex", faster: false }])).toBe("flex")
    expect(toggleSpeed([])).toBeUndefined()
    expect([boltsOf("flex", gpt), boltsOf("fast", gpt), boltsOf("ultrafast", gpt), boltsOf("priority", nova)]).toEqual([
      0, 1, 2, 1,
    ])
  })

  test("the effort scale lists every model's variants once, lowest first, with unknown names last", () => {
    expect(
      effortScale([
        { variants: { max: {}, low: {}, high: {} } },
        { variants: { none: {}, high: {}, turbo: {}, balanced: {} } },
        {},
      ]),
    ).toEqual(["none", "low", "high", "max", "balanced", "turbo"])
  })

  test("effort steps through only the levels the model has and stops at the ends", () => {
    const scale = ["none", "low", "medium", "high", "max"]
    const variants = ["high", "low", "max"]

    expect(stepEffort({ scale, variants, current: undefined, delta: 1 })).toBe("low")
    expect(stepEffort({ scale, variants, current: "low", delta: 1 })).toBe("high")
    expect(stepEffort({ scale, variants, current: "max", delta: 1 })).toBe("max")
    expect(stepEffort({ scale, variants, current: "low", delta: -1 })).toBeUndefined()
    expect(stepEffort({ scale, variants, current: undefined, delta: -1 })).toBeUndefined()
    // A level the model no longer offers restarts from Default.
    expect(stepEffort({ scale, variants, current: "medium", delta: 1 })).toBe("low")
  })

  test("moving a preset keeps the others in order and ignores a move off either end", () => {
    const list = [preset("a"), preset("b"), preset("c")]

    expect(movePreset(list, 0, 2).map((item) => item.modelID)).toEqual(["b", "c", "a"])
    expect(movePreset(list, 2, 1).map((item) => item.modelID)).toEqual(["a", "c", "b"])
    expect(movePreset(list, 0, -1)).toBe(list)
    expect(movePreset(list, 2, 3)).toBe(list)
  })

  test("one model served by several providers is found under each provider's spelling", () => {
    const direct = { id: "claude-opus-5-5", name: "Claude Opus 5.5", provider: { id: "anthropic" } }

    const routed = {
      id: "anthropic/claude-opus-5.5",
      name: "Anthropic: Claude Opus 5.5",
      provider: { id: "openrouter" },
    }

    const renamed = { id: "opus-latest", name: "Claude Opus 5.5", provider: { id: "claude-agent" } }
    const other = { id: "claude-sonnet-5-5", name: "Claude Sonnet 5.5", provider: { id: "anthropic" } }

    expect(sameModels(direct, [direct, routed, renamed, other])).toEqual([direct, routed, renamed])
  })

  test("who pays follows the provider and how it is signed in", () => {
    const model = (id: string, integrationID?: string, input = 3) => ({
      provider: { id, integrationID },
      cost: { input },
    })

    const none = new Set<string>()

    expect(payerOf(model("opencode-go", "opencode"), none)).toBe("go")
    expect(payerOf(model("opencode", "opencode", 0), none)).toBe("free")
    expect(payerOf(model("opencode", "opencode"), none)).toBe("console")
    expect(payerOf(model("console-anthropic", "opencode"), none)).toBe("console")
    expect(payerOf(model("claude-agent"), none)).toBe("plan")
    expect(payerOf(model("openai"), none)).toBe("key")
    expect(payerOf(model("openai"), new Set(["openai"]))).toBe("plan")
    // The menu groups by who is paid: one Console account whichever provider serves the model.
    expect(accountOf(model("console-z-ai", "opencode"))).toBe("console")
    expect(accountOf(model("console-fireworks-ai", "opencode"))).toBe(accountOf(model("opencode", "opencode")))
    expect(accountOf(model("opencode-go", "opencode"))).toBe("go")
    expect(accountOf(model("opencode", "opencode", 0))).toBe("free")
    expect(accountOf(model("claude-agent"))).toBe("claude-agent")
  })

  test("a model's maker comes from its family or ID, whoever serves it", () => {
    expect(makerOf({ id: "anthropic/claude-opus-5.5" })).toBe("anthropic")
    expect(makerOf({ id: "k3", family: "kimi" })).toBe("moonshotai")
    expect(makerOf({ id: "gpt-6.2-sol" })).toBe("openai")
    expect(makerOf({ id: "big-pickle", family: "pickle" })).toBeUndefined()
  })
})

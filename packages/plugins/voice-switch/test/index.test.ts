import { expect, test } from "bun:test"
import { filter, prepareVoiceProfile, sources, type VoiceModelDraft } from "../index.ts"

const model = (providerID: string, modelID: string): VoiceModelDraft => ({
  providerID,
  modelID,
  id: modelID,
  enabled: true,
  type: "realtime",
  status: "active",
  capabilities: { tools: true, output: ["audio"] },
})

const access = sources([
  { id: "openai", connections: [{ type: "credential", method: "oauth" }] },
  { id: "opencode", connections: [{ type: "credential", method: "oauth" }] },
  { id: "google", connections: [{ type: "env" }] },
])

test("prepareVoiceProfile clears forced-on GPT voice flags while preserving explicit bans and unrelated models", () => {
  const models: Record<string, { disabled?: boolean; name?: string }> = {
    "gpt-live-1": { disabled: true },
    "gpt-live-1.1": { disabled: false, name: "Live" },
    other: { disabled: false },
  }
  const profile = { providers: { opencode: { models } } }
  expect(prepareVoiceProfile(profile)).toEqual([
    { op: "add", path: "/providers/opencode/models/gpt-live-1.1/disabled", value: false },
  ])
  expect(models).toEqual({
    "gpt-live-1": { disabled: true },
    "gpt-live-1.1": { name: "Live" },
    other: { disabled: false },
  })
  expect(prepareVoiceProfile(profile)).toEqual([])
})

test("Console serves GPT Live with ChatGPT OAuth while chat and transcription models stay untouched", () => {
  const chat: VoiceModelDraft = { ...model("google", "gemini-text"), type: "chat" }
  const transcribe: VoiceModelDraft = {
    ...model("openai", "gpt-live-transcribe"),
    capabilities: { tools: false, output: ["text"] },
  }
  const snapshot = structuredClone([chat, transcribe])
  const calls = [
    model("openai", "gpt-live-1.1"),
    model("opencode", "gpt-live-1.1"),
    model("google", "gemini-4-live"),
    model("xai", "grok-voice-3.0"),
    model("openai", "gpt-realtime-2.1"),
  ]
  filter([...calls, chat, transcribe], access, "gpt")
  expect(calls.filter((m) => m.enabled).map((m) => m.providerID)).toEqual(["opencode"])
  expect([chat, transcribe]).toEqual(snapshot)
})

test("disabled or expired credentials are never promoted even when saved as preferred", () => {
  const blocked = sources([
    { id: "openai", connections: [{ type: "credential", method: "oauth" }] },
    { id: "google", connections: [{ type: "credential", method: "key", status: { status: "needs_auth" } }] },
  ])
  expect(filter([model("google", "gemini-4-live"), model("openai", "gpt-live-1.1")], blocked, "gemini").current).toBe(
    undefined,
  )
  const disabled = { ...model("google", "gemini-4-live"), enabled: false }
  expect(filter([disabled, model("opencode", "gpt-live-1.1")], access, "gemini").current).toBe("gpt")
  expect(disabled.enabled).toBe(false)
})

test("selecting Gemini Live enables Gemini 4 Live and maps the iOS alias to gemini-4-live", () => {
  const makeModels = () => [
    model("google", "gemini-3.8-live"),
    model("google", "gemini-4-live"),
    model("google", "gemini-3.8-live-extended-thinking"),
    model("google", "gemini-4-live-translate"),
  ]
  const off = makeModels()
  expect(filter(off, access, "gpt").current).toBe(undefined)
  expect(off.some((m) => m.enabled)).toBe(false)

  const calls = makeModels()
  expect(filter(calls, access, "gemini").gemini).toBe("gemini-4-live")
  expect(calls.filter((m) => m.enabled).map((m) => m.id)).toEqual(["gemini-3.8-live", "gemini-4-live"])
  expect(calls.filter((m) => m.enabled).map((m) => m.modelID)).toEqual(["gemini-4-live", "gemini-4-live"])

  for (const flags of [{ enabled: false }, { status: "deprecated" }]) {
    const pinned = { ...model("google", "gemini-3.8-live"), ...flags }
    filter([pinned, model("google", "gemini-4-live")], access, "gemini")
    expect(pinned.enabled && pinned.status !== "deprecated").toBe(false)
  }
})

test("when Gemini 4 Live is missing or blocked, never fall back to another Gemini voice model", () => {
  const four = model("google", "gemini-4-live")
  for (const choices of [[], [{ ...four, enabled: false }], [{ ...four, status: "deprecated" }]]) {
    const ios = model("google", "gemini-3.8-live")
    const state = filter([ios, ...choices], access, "gemini")
    expect(state.gemini).toBe(undefined)
    expect(ios.enabled).toBe(false)
  }
})

test("a separate OpenAI API key alongside ChatGPT OAuth scopes baseURL override only to GPT Live", () => {
  const mixed = sources([
    {
      id: "openai",
      connections: [
        { type: "credential", method: "oauth" },
        { type: "credential", method: "key" },
      ],
    },
  ])
  const voice: VoiceModelDraft = {
    ...model("openai", "gpt-live-1.1"),
    enabled: false,
    settings: { baseURL: "https://chatgpt.com/backend-api/codex" },
  }
  const text: VoiceModelDraft = { ...model("openai", "gpt-other"), enabled: false, type: "chat" }
  const other: VoiceModelDraft = { ...model("openai", "gpt-live-1"), enabled: false }
  expect(filter([voice, text, other], mixed, "gpt").current).toBe("gpt")
  expect(voice.settings?.baseURL).toBe("https://api.openai.com/v1")
  expect(voice.enabled).toBe(true)
  expect(text.enabled || other.enabled).toBe(false)

  const blocked = { ...model("openai", "gpt-live-1.1"), enabled: false }
  expect(
    filter([blocked], sources([{ id: "openai", connections: [{ type: "credential", method: "oauth" }] }]), "gpt")
      .current,
  ).toBe(undefined)
  expect(blocked.enabled).toBe(false)
})

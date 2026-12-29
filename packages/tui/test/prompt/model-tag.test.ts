import { expect, test } from "bun:test"
import { modelTagRanges, modelTags } from "../../src/prompt/model-tag"
import { expandTrackedPastedText } from "../../src/prompt/part"

const model = (providerID: string, id: string, name: string, variants: string[] = [], status = "active" as const) => ({
  providerID,
  id,
  name,
  status,
  variants: variants.map((id) => ({ id })),
})

const refs = (models: Parameters<typeof modelTags>[0]) =>
  Object.fromEntries([...modelTags(models).values()].map((tag) => [tag.name, tag.ref]))

const expand = (text: string, models: Parameters<typeof modelTags>[0]) =>
  expandTrackedPastedText(text, modelTagRanges(text, modelTags(models), "unicode"), "unicode")

const catalog = [
  model("cli-proxy", "claude-fable-5-1", "Fable 5.1", ["high", "xhigh"]),
  model("openai", "gpt-6-astra", "GPT-6 Astra", ["xhigh", "advisor-max"]),
]

test("names each model and each of its reasoning levels", () => {
  expect(refs(catalog)).toEqual({
    "fable5.1": "cli-proxy/claude-fable-5-1",
    "fable5.1-high": "cli-proxy/claude-fable-5-1#high",
    "fable5.1-xhigh": "cli-proxy/claude-fable-5-1#xhigh",
    "gpt-6-astra": "openai/gpt-6-astra",
    "gpt-6-astra-xhigh": "openai/gpt-6-astra#xhigh",
    "gpt-6-astra-advisor-max": "openai/gpt-6-astra#advisor-max",
  })
})

test("tells apart models that share a name", () => {
  expect(
    refs([
      model("anthropic", "claude-opus-5", "Opus 5"),
      model("cli-proxy", "claude-opus-5", "Opus 5"),
      model("cli-proxy", "claude-opus-5-dated", "Opus 5"),
    ]),
  ).toEqual({
    "anthropic/opus5": "anthropic/claude-opus-5",
    "cli-proxy/claude-opus-5": "cli-proxy/claude-opus-5",
    "cli-proxy/claude-opus-5-dated": "cli-proxy/claude-opus-5-dated",
  })
})

test("leaves out deprecated models", () => {
  expect(refs([{ ...model("openai", "old", "Old"), status: "deprecated" }])).toEqual({})
})

test("replaces every tag in a message, typed in any case and next to punctuation", () => {
  expect(expand("Distribute work between @GPT-6-Astra-xhigh and @fable5.1-xhigh, then @fable5.1.", catalog)).toBe(
    "Distribute work between @subagent(model: openai/gpt-6-astra#xhigh) and " +
      "@subagent(model: cli-proxy/claude-fable-5-1#xhigh), then @subagent(model: cli-proxy/claude-fable-5-1).",
  )
})

test("replaces tags after wide characters and on later lines", () => {
  expect(expand("日本語 👩‍💻\n@fable5.1 go", catalog)).toBe("日本語 👩‍💻\n@subagent(model: cli-proxy/claude-fable-5-1) go")
})

test("leaves unknown names, emails and an already expanded message alone", () => {
  const text = "@fable5.2-xhigh me@fable5.1 @src/index.ts @subagent(model: cli-proxy/claude-fable-5-1#xhigh)"
  expect(expand(text, catalog)).toBe(text)
})

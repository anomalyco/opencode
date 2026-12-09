import { describe, expect, test } from "bun:test"
import type { ConfigEntry } from "@opencode/client/promise"
import {
  CUSTOM_PROVIDER_PACKAGES,
  customProviderConfig,
  customProviderID,
  customProviderIssue,
  savedCustomProviders,
} from "./custom-provider"

describe("customProviderID", () => {
  test("derives a model-reference-safe id from the display name", () => {
    expect(customProviderID("DeepSeek Harness", [])).toBe("deepseek-harness")
    expect(customProviderID("  Acme / LLM v2! ", [])).toBe("acme-llm-v2")
  })

  test("avoids ids that are already taken", () => {
    expect(customProviderID("Acme", ["acme"])).toBe("acme-2")
    expect(customProviderID("Acme", ["acme", "acme-2"])).toBe("acme-3")
  })

  test("falls back to a generic id when the name has no usable characters", () => {
    expect(customProviderID("???", [])).toBe("custom")
  })
})

describe("customProviderIssue", () => {
  const valid = { name: "Acme", baseURL: "https://llm.acme.example/v1", models: ["qwen3-coder"] }

  test("accepts a complete form", () => {
    expect(customProviderIssue(valid)).toBeUndefined()
  })

  test("names the first missing or invalid field", () => {
    expect(customProviderIssue({ ...valid, name: " " })).toBe("name")
    expect(customProviderIssue({ ...valid, baseURL: "llm.acme.example" })).toBe("baseURL")
    expect(customProviderIssue({ ...valid, baseURL: "ftp://llm.acme.example" })).toBe("baseURL")
    expect(customProviderIssue({ ...valid, models: [] })).toBe("models")
  })
})

describe("customProviderConfig", () => {
  test("builds an OpenAI-compatible provider entry with the chosen models", () => {
    expect(
      customProviderConfig({
        name: " Acme ",
        api: "openai",
        baseURL: " https://llm.acme.example/v1/ ",
        models: [{ id: "qwen3-coder" }, { id: "kimi-k3", name: "Kimi K3" }],
      }),
    ).toEqual({
      name: "Acme",
      package: "@opencode/ai/providers/openai-compatible",
      settings: { baseURL: "https://llm.acme.example/v1" },
      models: { "qwen3-coder": {}, "kimi-k3": { name: "Kimi K3" } },
    })
  })

  test("uses the Anthropic-compatible package for Anthropic APIs", () => {
    expect(
      customProviderConfig({ name: "Relay", api: "anthropic", baseURL: "https://relay.example/v1", models: [] })
        .package,
    ).toBe(CUSTOM_PROVIDER_PACKAGES.anthropic)
  })
})

describe("savedCustomProviders", () => {
  const document = (info: Extract<ConfigEntry, { type: "document" }>["info"], path: string): ConfigEntry => ({
    type: "document",
    path,
    info,
  })

  test("lists global-config providers that use a compatible package, latest definition winning", () => {
    const entries: ConfigEntry[] = [
      document(
        {
          providers: {
            acme: {
              name: "Acme Old",
              package: CUSTOM_PROVIDER_PACKAGES.openai,
              settings: { baseURL: "https://old.example/v1" },
              models: { a: {} },
            },
            openai: { settings: { encoding: "none" } },
          },
        },
        "/home/me/.config/opencode/opencode.json",
      ),
      document(
        {
          providers: {
            acme: {
              name: "Acme",
              package: CUSTOM_PROVIDER_PACKAGES.openai,
              settings: { baseURL: "https://llm.acme.example/v1" },
              models: { a: {}, b: { name: "Model B" } },
            },
            relay: { name: "Relay", package: CUSTOM_PROVIDER_PACKAGES.anthropic, models: {} },
          },
        },
        "/home/me/.config/opencode/opencode.jsonc",
      ),
      { type: "directory", path: "/work/project" },
      document(
        { providers: { local: { package: CUSTOM_PROVIDER_PACKAGES.openai } } },
        "/work/project/opencode.json",
      ),
    ]

    expect(savedCustomProviders(entries)).toEqual([
      {
        id: "acme",
        name: "Acme",
        api: "openai",
        baseURL: "https://llm.acme.example/v1",
        models: [{ id: "a" }, { id: "b", name: "Model B" }],
      },
      { id: "relay", name: "Relay", api: "anthropic", baseURL: undefined, models: [] },
    ])
  })
})

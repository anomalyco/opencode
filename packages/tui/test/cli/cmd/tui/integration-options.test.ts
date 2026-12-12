import { describe, expect, test } from "bun:test"
import type { IntegrationInfo } from "@opencode/client"
import {
  connectChoices,
  connectionSummary,
  connectMethods,
  credentialConnections,
  integrationMembers,
  integrationOptions,
} from "../../../../src/component/dialog-integration"

const integration = (value: Partial<IntegrationInfo> & Pick<IntegrationInfo, "id" | "name">): IntegrationInfo => ({
  methods: [],
  connections: [],
  ...value,
})

describe("integrationOptions", () => {
  test("keeps popular integrations first and sorts the rest alphabetically", () => {
    expect(
      integrationOptions([
        integration({ id: "mistral", name: "Mistral" }),
        integration({ id: "github-copilot", name: "GitHub Copilot" }),
        integration({ id: "openai", name: "OpenAI" }),
        integration({ id: "custom-z", name: "Zebra" }),
        integration({ id: "claude-agent", name: "Claude Agent" }),
        integration({ id: "anthropic", name: "Anthropic" }),
        integration({ id: "opencode", name: "OpenCode Zen" }),
        integration({
          id: "opencode-go",
          name: "OpenCode Go",
          connections: [{ type: "credential", id: "go", label: "Go", method: "key" }],
        }),
      ]).map((item) => item.id),
    ).toEqual(["opencode", "opencode-go", "openai", "anthropic", "github-copilot", "mistral", "custom-z"])
  })

  test("offers Claude Agent's sign-in from Anthropic's row, ahead of the API key", () => {
    const anthropic = integration({ id: "anthropic", name: "Anthropic", methods: [{ type: "key", label: "API key" }] })
    const claude = integration({
      id: "claude-agent",
      name: "Claude Agent",
      methods: [{ type: "external", id: "claude-login", label: "Claude Agent" }],
    })

    expect(
      connectChoices(integrationMembers(anthropic, [claude, anthropic])).map((choice) => [
        choice.integration.id,
        choice.method.type,
      ]),
    ).toEqual([
      ["claude-agent", "external"],
      ["anthropic", "key"],
    ])
    // Without Anthropic to list it under, Claude Agent keeps its own row.
    expect(integrationOptions([claude]).map((item) => item.id)).toEqual(["claude-agent"])
  })

  test("hides OpenCode Go until a Go key is saved", () => {
    expect(
      integrationOptions([
        integration({ id: "opencode", name: "OpenCode Zen" }),
        integration({
          id: "opencode-go",
          name: "OpenCode Go",
          connections: [{ type: "env", name: "OPENCODE_API_KEY" }],
        }),
      ]).map((item) => item.id),
    ).toEqual(["opencode"])
  })
})

describe("connectMethods", () => {
  test("offers key and OAuth methods but not environment discovery", () => {
    expect(
      connectMethods(
        integration({
          id: "example",
          name: "Example",
          methods: [
            { type: "env", names: ["EXAMPLE_KEY"] },
            { type: "key", label: "API key" },
            { type: "oauth", id: "account", label: "Account" },
          ],
        }),
      ).map((method) => method.type),
    ).toEqual(["oauth", "key"])
  })
})

describe("credentialConnections", () => {
  test("returns removable credential connections only", () => {
    expect(
      credentialConnections(
        integration({
          id: "example",
          name: "Example",
          connections: [
            { type: "env", name: "EXAMPLE_KEY" },
            { type: "credential", method: "key", id: "cred_1", label: "Work" },
          ],
        }),
      ),
    ).toEqual([{ type: "credential", method: "key", id: "cred_1", label: "Work" }])
  })
})

describe("connectionSummary", () => {
  test("counts several connections", () => {
    expect(
      connectionSummary(
        integration({
          id: "example",
          name: "Example",
          connections: [
            { type: "credential", method: "key", id: "cred_1", label: "Work" },
            { type: "env", name: "EXAMPLE_KEY" },
          ],
        }),
      ),
    ).toBe("2 connections")
  })
})

import { OpenAIUsage } from "@opencode/core/plugin/provider/openai-usage"
import { describe, expect, test } from "bun:test"
import { UsageAccounts } from "@opencode/core/usage-accounts"
import { Model } from "@opencode/schema/model"
import { Money } from "@opencode/schema/money"
import { Provider } from "@opencode/schema/provider"

const resetsAt = Date.parse("2027-01-01T00:00:00Z")
const meter = (percent: number, limited = false) => ({ percent, limited, resetsAt })

describe("UsageAccounts.fromConsole", () => {
  test("reports Go's windows and the workspace's budgets as two accounts", () => {
    const accounts = UsageAccounts.fromConsole(
      {
        workspace: { id: "wrk_acme", name: "Acme", usageURL: "https://opencode.ai/wrk_acme/activity/overview" },
        go: { rolling: meter(100, true), weekly: meter(18), monthly: meter(7) },
        budgets: [
          {
            id: "rule_all",
            limit: Money.USD.make(150),
            spent: Money.USD.make(96.3),
            scope: "each",
            per: "set",
            coverage: "all",
            models: [],
            vendors: [],
            picked: false,
            shared: false,
            resetsAt,
          },
          {
            id: "rule_anthropic",
            limit: Money.USD.make(1_000),
            spent: Money.USD.make(1_000.5),
            scope: "combined",
            per: "set",
            coverage: "models",
            models: [
              {
                providerID: Provider.ID.make("acme-litellm"),
                modelID: Model.ID.make("claude-opus-5"),
                name: "Claude Opus 5",
              },
            ],
            vendors: ["Anthropic"],
            picked: false,
            shared: true,
            resetsAt,
          },
        ],
      },
      [Provider.ID.make("opencode"), Provider.ID.make("acme-litellm")],
    )

    expect<unknown>(accounts).toEqual([
      {
        id: "opencode-go",
        providers: ["opencode-go"],
        name: "OpenCode Go",
        label: "Acme",
        url: "https://opencode.ai/wrk_acme/activity/overview",
        checkedAt: expect.any(Number),
        limits: [
          {
            id: "rolling",
            name: "5-hour",
            scope: "you",
            amount: { kind: "percent", percent: 100 },
            limited: true,
            window: 18_000_000,
            resetsAt,
          },
          expect.objectContaining({ id: "weekly", amount: { kind: "percent", percent: 18 }, limited: false }),
          expect.objectContaining({ id: "monthly", amount: { kind: "percent", percent: 7 }, limited: false }),
        ],
      },
      {
        id: "opencode",
        providers: ["opencode", "acme-litellm"],
        name: "OpenCode Console",
        label: "Acme",
        url: "https://opencode.ai/wrk_acme/activity/overview",
        checkedAt: expect.any(Number),
        limits: [
          {
            id: "rule_all",
            name: "All spend",
            scope: "you",
            setBy: "Acme admins",
            amount: { kind: "money", spent: 96.3, limit: 150 },
            limited: false,
            resetsAt,
          },
          {
            id: "rule_anthropic",
            name: "Anthropic models",
            scope: "shared",
            sharedWith: "everyone in Acme",
            setBy: "Acme admins",
            amount: { kind: "money", spent: 1_000.5, limit: 1_000 },
            limited: true,
            resetsAt,
            models: [{ providerID: "acme-litellm", modelID: "claude-opus-5", name: "Claude Opus 5" }],
          },
        ],
      },
    ])
  })

  test("reports no Console account for a workspace without budgets", () => {
    expect(
      UsageAccounts.fromConsole(
        { workspace: { id: "wrk_solo", usageURL: "https://opencode.ai/wrk_solo" }, budgets: [] },
        [Provider.ID.make("opencode")],
      ),
    ).toEqual([])
  })
})

describe("ChatGPT usage", () => {
  test("a weekly-only subscription reports its week as the primary window", () => {
    const accounts = OpenAIUsage.accounts({
      plan_type: "pro",
      rate_limit: {
        primary_window: { used_percent: 2, limit_window_seconds: 604800, reset_at: 1797663905 },
        secondary_window: null,
        limit_reached: false,
      },
    })
    expect(accounts[0].name).toBe("ChatGPT Pro")
    expect(accounts[0].limits).toMatchObject([
      { name: "Weekly", amount: { kind: "percent", percent: 2 }, window: 604800000, resetsAt: 1797663905000 },
    ])
  })

  test("distinguishes a reached short window from remaining weekly capacity", () => {
    const accounts = OpenAIUsage.accounts({
      rate_limit: {
        primary_window: { used_percent: 100, limit_window_seconds: 18000, reset_at: 1797663905 },
        secondary_window: { used_percent: 60, limit_window_seconds: 604800, reset_at: 1797863905 },
        limit_reached: true,
      },
    })
    expect(accounts[0].limits).toMatchObject([
      { name: "5-hour", limited: true },
      { name: "Weekly", limited: false },
    ])
    expect(OpenAIUsage.accounts({ rate_limit: null })).toEqual([])
  })
})

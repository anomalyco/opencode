import type { UsageLimitsAccount, UsageLimitsLimit } from "@opencode/client/promise"

const hour = 3_600_000

const day = 24 * hour

const at = (hours: number) => Date.now() + hours * hour

const limit = (
  input: Partial<UsageLimitsLimit> & Pick<UsageLimitsLimit, "id" | "name" | "amount">,
): UsageLimitsLimit => ({
  scope: "you",
  limited: false,
  ...input,
})

const percent = (value: number) => ({ kind: "percent" as const, percent: value })

const money = (spent: number, cap: number) => ({ kind: "money" as const, spent, limit: cap })

/** Accounts as each provider would report them: windows, budgets, counts and balances in one shape. */
export const fixtures = {
  go: (rolling = 42): UsageLimitsAccount => ({
    id: "go",
    providers: ["opencode-go"],
    name: "OpenCode Go",
    label: "Acme",
    url: "https://opencode.ai/workspace/wrk_lab/go",
    checkedAt: Date.now(),
    limits: [
      limit({
        id: "rolling",
        name: "5-hour",
        amount: percent(rolling),
        limited: rolling >= 100,
        window: 5 * hour,
        resetsAt: at(3),
      }),
      limit({ id: "weekly", name: "Weekly", amount: percent(18), window: 7 * day, resetsAt: at(100) }),
      limit({ id: "monthly", name: "Monthly", amount: percent(7), window: 30 * day, resetsAt: at(500) }),
    ],
  }),
  console: (): UsageLimitsAccount => ({
    id: "console",
    providers: ["opencode"],
    name: "OpenCode Zen",
    label: "Acme",
    balance: 212.4,
    url: "https://opencode.ai/workspace/wrk_lab/activity/overview",
    checkedAt: Date.now(),
    limits: [
      limit({ id: "anthropic", name: "Anthropic models", amount: money(123.14, 150), resetsAt: at(21 * 24) }),
      limit({
        id: "pool",
        name: "All spend",
        scope: "shared",
        sharedWith: "everyone in Acme",
        amount: money(394.57, 1_000),
        resetsAt: at(21 * 24),
      }),
    ],
  }),
  litellm: (team: "ok" | "soft" | "reached" = "soft"): UsageLimitsAccount => ({
    id: "litellm",
    providers: ["litellm"],
    name: "LiteLLM",
    label: "maria@acme.dev · Platform",
    url: "https://litellm.acme.dev/ui/?page=usage",
    checkedAt: Date.now(),
    limits: [
      limit({ id: "key", name: "This key", amount: money(12.4, 50), resetsAt: at(9 * 24) }),
      limit({ id: "user", name: "You", amount: money(88.1, 200), resetsAt: at(19 * 24) }),
      limit({
        id: "team",
        name: "Team Platform",
        scope: "shared",
        sharedWith: "the Platform team",
        amount: money({ ok: 212.3, soft: 431.75, reached: 500.2 }[team], 500),
        warning: team === "soft",
        limited: team === "reached",
        resetsAt: at(19 * 24),
      }),
      limit({
        id: "model:claude-opus-5",
        name: "claude-opus-5 budget",
        amount: money(31.2, 40),
        models: [{ providerID: "litellm", modelID: "claude-opus-5", name: "claude-opus-5" }],
        resetsAt: at(9 * 24),
      }),
    ],
  }),
  chatgpt: (): UsageLimitsAccount => ({
    id: "chatgpt",
    providers: ["openai"],
    name: "ChatGPT Pro",
    label: "maria@acme.dev",
    url: "https://chatgpt.com/codex/settings/usage",
    checkedAt: Date.now(),
    limits: [
      limit({ id: "primary", name: "5-hour", amount: percent(64), window: 5 * hour, resetsAt: at(1.5) }),
      limit({ id: "secondary", name: "Weekly", amount: percent(31), window: 7 * day, resetsAt: at(80) }),
    ],
  }),
  copilot: (): UsageLimitsAccount => ({
    id: "copilot",
    providers: ["github-copilot"],
    name: "GitHub Copilot",
    label: "@maria",
    url: "https://github.com/settings/copilot/features",
    checkedAt: Date.now(),
    limits: [
      limit({
        id: "premium",
        name: "Premium requests",
        amount: { kind: "count", used: 212, limit: 300, unit: "requests" },
        resetsAt: at(16 * 24),
      }),
    ],
  }),
  openrouter: (): UsageLimitsAccount => ({
    id: "openrouter",
    providers: ["openrouter"],
    name: "OpenRouter",
    label: "key opencode-laptop",
    balance: 41.2,
    url: "https://openrouter.ai/settings/keys",
    checkedAt: Date.now(),
    limits: [limit({ id: "key", name: "Key limit", amount: money(75, 100), resetsAt: at(12 * 24) })],
  }),
}

/**
 * A Console workspace that connects its own LiteLLM gateway (BYOK): members reach it through Console, so Console reports
 * its own policy budgets on it beside the gateway key's budget, which only Console can read.
 */
export const viaConsole = (gateway: "ok" | "reached" = "ok"): UsageLimitsAccount => ({
  id: "console:acme",
  providers: ["opencode", "acme-litellm"],
  name: "OpenCode Console",
  label: "Acme",
  url: "https://opencode.ai/workspace/wrk_lab/activity/overview",
  checkedAt: Date.now(),
  limits: [
    limit({ id: "all", name: "All spend", setBy: "Acme admins", amount: money(96.3, 150), resetsAt: at(21 * 24) }),
    limit({
      id: "anthropic",
      name: "Anthropic models",
      setBy: "Acme admins",
      amount: money(51.2, 60),
      models: [
        { providerID: "acme-litellm", modelID: "claude-opus-5", name: "Claude Opus 5" },
        { providerID: "opencode", modelID: "claude-opus-5-5", name: "Claude Opus 5.5" },
      ],
      resetsAt: at(21 * 24),
    }),
    limit({
      id: "gateway",
      name: "LiteLLM gateway key",
      setBy: "LiteLLM",
      scope: "shared",
      sharedWith: "everyone in Acme",
      amount: money(gateway === "reached" ? 2_000 : 1_412.5, 2_000),
      limited: gateway === "reached",
      providers: ["acme-litellm"],
      resetsAt: at(19 * 24),
    }),
  ],
})

export const allAccounts = (team: "ok" | "soft" | "reached" = "soft") => [
  fixtures.go(),
  fixtures.console(),
  fixtures.litellm(team),
  fixtures.chatgpt(),
  fixtures.copilot(),
  fixtures.openrouter(),
]

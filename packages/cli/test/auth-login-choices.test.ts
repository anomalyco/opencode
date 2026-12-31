import { expect, test } from "bun:test"
import { Effect, Fiber } from "effect"
import { TestClock } from "effect/testing"
import { EOL } from "node:os"
import { OpenCode, type IntegrationInfo } from "@opencode/client"
import { it } from "../../core/test/lib/effect"
import { formatConnections } from "../src/commands/handlers/auth/list"
import { connectedMessage, loginChoices } from "../src/commands/handlers/auth/login"
import { resolveIntegration } from "../src/commands/handlers/auth/shared"
import { matchesIntegration } from "../src/ui/integration-picker"

const integration = (value: Partial<IntegrationInfo> & Pick<IntegrationInfo, "id" | "name">): IntegrationInfo => ({
  methods: [{ type: "key" }],
  connections: [],
  ...value,
})

test("ranks OpenCode first ahead of MCP servers while keeping stable login IDs", () => {
  expect(
    loginChoices([
      integration({ id: "mistral", name: "Mistral" }),
      integration({ id: "github-copilot", name: "GitHub Copilot" }),
      integration({ id: "claude-agent", name: "Claude Agent" }),
      integration({ id: "anthropic", name: "Anthropic" }),
      integration({ id: "openai", name: "OpenAI" }),
      integration({ id: "google-ai-plan", name: "Google AI Ultra plan" }),
      integration({ id: "linear", name: "Linear", metadata: { source: "mcp" } }),
      integration({ id: "github", name: "GitHub", metadata: { source: "mcp" } }),
      integration({ id: "opencode", name: "OpenCode" }),
      integration({
        id: "opencode-go",
        name: "OpenCode Go",
        connections: [{ type: "credential", id: "go", label: "Go", method: "key" }],
      }),
      integration({ id: "unused", name: "Unused", methods: [{ type: "env", names: ["UNUSED_KEY"] }] }),
    ]),
  ).toEqual([
    {
      value: "opencode",
      label: "OpenCode",
      category: "Popular",
      connected: false,
      keywords: ["console", "go", "zen", "plus", "account"],
    },
    { value: "opencode-go", label: "OpenCode Go", category: "Popular", connected: true },
    { value: "google-ai-plan", label: "Google AI Ultra plan", category: "Popular", connected: false },
    { value: "openai", label: "OpenAI", category: "Popular", connected: false },
    { value: "anthropic", label: "Anthropic", category: "Popular", connected: false },
    { value: "claude-agent", label: "Claude Agent", category: "Popular", connected: false },
    { value: "github-copilot", label: "GitHub Copilot", category: "Popular", connected: false },
    { value: "github", label: "GitHub", category: "MCP", connected: false },
    { value: "linear", label: "Linear", category: "MCP", connected: false },
    { value: "mistral", label: "Mistral", category: "Services", connected: false },
  ])
})

test("hides OpenCode Go until a Go key is saved", () => {
  expect(
    loginChoices([
      integration({ id: "opencode", name: "OpenCode" }),
      integration({ id: "opencode-go", name: "OpenCode Go", connections: [{ type: "env", name: "OPENCODE_API_KEY" }] }),
    ]).map((choice) => choice.value),
  ).toEqual(["opencode"])
})

test("matches OpenCode on related search terms in the picker", () => {
  const [choice] = loginChoices([integration({ id: "opencode", name: "OpenCode" })])
  for (const term of ["console", "go", "zen", "plus", "account", "CONSOLE"]) {
    expect(matchesIntegration(term, choice)).toBe(true)
  }
  expect(matchesIntegration("unrelated", choice)).toBe(false)
})

test("resolves OpenCode target aliases without overriding exact IDs or names", async () => {
  const list = [
    integration({ id: "opencode", name: "OpenCode" }),
    integration({ id: "opencode-go", name: "OpenCode Go" }),
  ]
  for (const target of ["console", "zen", "go", "Console"]) {
    expect((await Effect.runPromise(resolveIntegration(list, target))).id).toBe("opencode")
  }
  expect((await Effect.runPromise(resolveIntegration(list, "opencode-go"))).id).toBe("opencode-go")

  const withCollision = [...list, integration({ id: "mcp_console", name: "console", metadata: { source: "mcp" } })]
  expect((await Effect.runPromise(resolveIntegration(withCollision, "console"))).id).toBe("mcp_console")
})

it.effect("reports a successful login and aborts a stalled account label lookup", () =>
  Effect.gen(function* () {
    const lookup = Promise.withResolvers<RequestInit["signal"]>()
    const client = OpenCode.make({
      baseUrl: "https://example.test",
      fetch: Object.assign(
        (_: RequestInfo | URL, init?: RequestInit) => {
          lookup.resolve(init?.signal)
          return new Promise<Response>(() => {})
        },
        { preconnect: fetch.preconnect },
      ),
    })
    const login = yield* connectedMessage(client, integration({ id: "opencode", name: "OpenCode" })).pipe(
      Effect.forkChild({ startImmediately: true }),
    )
    const signal = yield* Effect.promise(() => lookup.promise)
    yield* TestClock.adjust("1 second")
    expect(signal?.aborted).toBe(true)
    expect(yield* Fiber.join(login)).toBe("Connected to OpenCode")
  }),
)

test("formats active markers and needs_auth status in auth list output", () => {
  const lines = formatConnections([
    integration({
      id: "opencode",
      name: "OpenCode",
      connections: [
        { type: "credential", id: "cred_1", label: "Acme", method: "oauth" },
        {
          type: "credential",
          id: "cred_2",
          label: "Personal",
          method: "oauth",
          status: { status: "needs_auth", message: "Session expired" },
        },
      ],
    }),
    integration({
      id: "anthropic",
      name: "Anthropic",
      connections: [{ type: "credential", id: "cred_3", label: "Anthropic", method: "key" }],
    }),
  ]).split(EOL)

  expect(lines[0]).toMatch(/^OpenCode\s+Acme\s+stored \(active\)$/)
  expect(lines[1]).toMatch(/^OpenCode\s+Personal\s+stored \(re-auth required: Session expired\)$/)
  expect(lines[2]).toMatch(/^Anthropic\s+Anthropic\s+stored$/)
})

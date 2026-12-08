import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai, type DecisionModel, type DecisionOptions } from "../../src/effect.js"
import { Baseten } from "../../src/providers/baseten.js"
import { CloudflareAIGateway } from "../../src/providers/cloudflare-ai-gateway.js"
import { CloudflareWorkersAI } from "../../src/providers/cloudflare-workers-ai.js"
import { DigitalOcean } from "../../src/providers/digitalocean.js"
import { Google } from "../../src/providers/google.js"
import { OpenAI } from "../../src/providers/openai.js"
import { OpenCode } from "../../src/providers/opencode.js"
import { OpenRouter } from "../../src/providers/openrouter.js"
import { TypeSafeAI } from "../../src/providers/typesafe-ai.js"
import { recordedTests } from "../recorded-test.js"

const questions = [
  {
    name: "department",
    type: "choice",
    instructions: "Which team should handle this support request?",
    choices: [
      { value: "billing", description: "Payments, invoices, refunds, or failed charges" },
      { value: "technical", description: "Bugs, outages, or integrations" },
      { value: "sales", description: "Pricing, upgrades, or new accounts" },
    ],
  },
  {
    name: "urgency",
    type: "score",
    instructions: "How urgent is this support request?",
    levels: [
      { label: "Can wait for normal support" },
      { label: "Needs prompt attention" },
      { label: "Actively blocking revenue" },
    ],
  },
  { name: "refund", type: "predicate", instructions: "Is the customer asking for a refund?" },
] as const

const ticket = "I was charged twice for the same invoice. Please refund the duplicate payment today."

const typesafe = recordedTests({
  prefix: "typesafe-decision",
  provider: "typesafe-ai",
  protocol: "system-one",
  requires: ["TYPESAFE_API_KEY"],
  metadata: { model: "jev-latest" },
})

const opencode = recordedTests({
  prefix: "opencode-decision",
  provider: "opencode",
  protocol: "system-one",
  requires: ["OPENCODE_API_KEY"],
  metadata: { model: "jev-1.13-free" },
})

const openrouter = recordedTests({
  prefix: "openrouter-decision",
  provider: "openrouter",
  protocol: "system-one",
  requires: ["OPENROUTER_API_KEY"],
  metadata: { model: "typesafe/jev-1.13" },
})

const openai = recordedTests({
  prefix: "openai-decision",
  provider: "openai",
  protocol: "openai-decisions",
  requires: ["OPENAI_API_KEY"],
  metadata: { model: "gpt-6-luna" },
})

const google = recordedTests({
  prefix: "google-decision",
  provider: "google",
  protocol: "google-decisions",
  requires: ["GOOGLE_API_KEY"],
  metadata: { model: "gemini-decision-1" },
})

const cloudflareOptions = {
  redact: { url: (url: string) => url.replace(/\/client\/v4\/accounts\/[^/]+\//, "/client/v4/accounts/{account}/") },
}

const cloudflareWorkersAI = recordedTests({
  prefix: "cloudflare-workers-ai-decision",
  provider: "cloudflare-workers-ai",
  protocol: "system-one",
  requires: ["CLOUDFLARE_ACCOUNT_ID", "CLOUDFLARE_API_KEY"],
  metadata: { model: "@cf/cloudflare/clef" },
  options: cloudflareOptions,
})

const cloudflareAIGateway = recordedTests({
  prefix: "cloudflare-ai-gateway-decision",
  provider: "cloudflare-ai-gateway",
  protocol: "system-one",
  requires: ["CLOUDFLARE_ACCOUNT_ID", "CLOUDFLARE_API_TOKEN"],
  metadata: { model: "typesafe/jev" },
  options: cloudflareOptions,
})

const baseten = recordedTests({
  prefix: "baseten-decision",
  provider: "baseten",
  protocol: "system-one",
  requires: ["BASETEN_API_KEY"],
  metadata: { model: "decision-models/baseten-elephant-9b-latest" },
})

const digitalocean = recordedTests({
  prefix: "digitalocean-decision",
  provider: "digitalocean",
  protocol: "system-one",
  requires: ["DIGITALOCEAN_API_KEY"],
  metadata: { model: "typesafe-jev-1.13.0" },
})

describe("Decision recorded", () => {
  typesafe.effect("decides choice score and predicate questions", () =>
    assertDecision(
      TypeSafeAI.typesafeAI({ apiKey: process.env.TYPESAFE_API_KEY ?? "fixture" }).decision("jev-latest", {
        api: "system-one",
      }),
    ),
  )

  opencode.effect("decides choice score and predicate questions", () =>
    assertDecision(
      OpenCode.opencode({ apiKey: process.env.OPENCODE_API_KEY ?? "fixture" }).decision("jev-1.13-free", {
        api: "system-one",
      }),
    ),
  )

  openrouter.effect("decides choice score and predicate questions", () =>
    assertDecision(
      OpenRouter.openrouter({ apiKey: process.env.OPENROUTER_API_KEY ?? "fixture" }).decision("typesafe/jev-1.13", {
        api: "system-one",
      }),
    ),
  )

  openai.effect("decides choice score and predicate questions about JSON state", () =>
    assertDecision(
      OpenAI.openai({ apiKey: process.env.OPENAI_API_KEY ?? "fixture" }).decision("gpt-6-luna", {
        api: "openai-decisions",
      }),
      {
        ticket,
        plan: "pro",
      },
    ).pipe(
      Effect.map((response) => {
        expect(response.native?.openai).toMatchObject({ model: "gpt-6-luna", usage: { input_tokens: 430 } })
        expect(response.usage?.outputTokens).toBe(0)
      }),
    ),
  )

  google.effect("decides choice score and predicate questions", () =>
    assertDecision(
      Google.google({ apiKey: process.env.GOOGLE_API_KEY ?? "fixture" }).decision("gemini-decision-1", {
        api: "google-decisions",
      }),
    ).pipe(
      Effect.map((response) => {
        expect(response.usage?.outputTokens).toBe(0)
        expect(response.native?.google?.usage).toMatchObject({ input_tokens_by_modality: expect.any(Array) })
      }),
    ),
  )

  cloudflareWorkersAI.effect("decides choice score and predicate questions", () =>
    assertDecision(
      CloudflareWorkersAI.cloudflareWorkersAI({
        accountId: process.env.CLOUDFLARE_ACCOUNT_ID ?? "fixture-account",
        apiKey: process.env.CLOUDFLARE_API_KEY ?? "fixture",
      }).decision("@cf/cloudflare/clef", { api: "cloudflare-run-decisions" }),
    ),
  )

  cloudflareAIGateway.effect("decides choice score and predicate questions", () =>
    assertDecision(
      CloudflareAIGateway.cloudflareAIGateway({
        accountId: process.env.CLOUDFLARE_ACCOUNT_ID ?? "fixture-account",
        gatewayApiKey: process.env.CLOUDFLARE_API_TOKEN ?? "fixture",
      }).decision("typesafe/jev", { api: "cloudflare-run-decisions" }),
    ),
  )

  baseten.effect("decides choice score and predicate questions", () =>
    assertDecision(
      Baseten.baseten({ apiKey: process.env.BASETEN_API_KEY ?? "fixture" }).decision(
        "decision-models/baseten-elephant-9b-latest",
        { api: "baseten-system-one" },
      ),
    ),
  )

  digitalocean.effect("decides choice score and predicate questions", () =>
    assertDecision(
      DigitalOcean.digitalocean({ apiKey: process.env.DIGITALOCEAN_API_KEY ?? "fixture" }).decision(
        "typesafe-jev-1.13.0",
        {
          api: "system-one",
        },
      ),
    ),
  )
})

const assertDecision = <Options extends DecisionOptions>(
  model: DecisionModel<Options>,
  input: Parameters<typeof ai.decision.generate>[0]["input"] = [{ type: "text", text: ticket }],
) =>
  Effect.gen(function* () {
    const response = yield* ai.decision.generate({ model, input, questions })
    const [department, urgency, refund] = response.answers
    if (department.type === "error" || urgency.type === "error" || refund.type === "error")
      throw new Error("expected every question to be answered")
    expect(department.choice).toBe("billing")
    expect(department.probabilities.find((item) => item.value === "billing")?.probability).toBeGreaterThan(0.5)
    expect(department.confidence).toBeGreaterThan(0)
    expect(urgency.probabilities.map((item) => item.label)).toEqual(questions[1].levels.map((level) => level.label))
    expect(urgency.score).toBeGreaterThanOrEqual(0)
    expect(urgency.score).toBeLessThanOrEqual(2)
    expect(urgency.confidence).toBeGreaterThan(0)
    expect(refund.probability).toBeGreaterThan(0.5)
    expect(response.usage?.inputTokens).toBeGreaterThan(0)
    return response
  })

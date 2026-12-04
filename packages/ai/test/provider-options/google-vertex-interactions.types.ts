import { Api } from "../../src/api.js"
import { ai, LanguageModel } from "../../src/effect.js"
import { GoogleVertex } from "../../src/providers/google-vertex.js"
import { Auth } from "../../src/route/auth.js"
import { model } from "../../src/providers/google-vertex/interactions.js"

const selected = GoogleVertex.googleVertex({ project: "project" }).model("gemini-3.8-flash", { api: "interactions" })

ai.request({
  model: selected,
  prompt: "Hello",
  providerOptions: { thinkingLevel: "low", thinkingSummaries: "auto", serviceTier: "flex", store: false },
})

ai.request({
  model: selected,
  prompt: "Hello",
  // @ts-expect-error Interactions store must be boolean.
  providerOptions: { store: "yes" },
})

LanguageModel.update(selected, { api: Api.record(selected.api).with({ auth: Auth.bearer("token") }) })
// @ts-expect-error Public API settings take API key data, not auth definitions.
selected.api.with({ auth: Auth.bearer("token") })
GoogleVertex.googleVertex({ apiKey: "key" })
// @ts-expect-error API keys and OAuth credentials are mutually exclusive.
GoogleVertex.googleVertex({ apiKey: "key", accessToken: "token" })
model("gemini-3.8-flash", { project: "project", thinkingLevel: "low" })
// @ts-expect-error Package settings also reject conflicting credentials.
model("gemini-3.8-flash", { apiKey: "key", accessToken: "token" })

import { define } from "@opencode/plugin/effect/plugin"
import { Effect } from "effect"
import { Integration } from "../../integration.js"
import type { Model } from "../../model.js"
import { Provider } from "../../provider.js"
import { SessionCompaction } from "../../session/compaction.js"
import type { PluginInternal } from "../internal.js"
import { storedCredential } from "./credential-settings.js"
import { ProviderRefresh } from "./refresh.js"

const integrationID = Integration.ID.make("openai")
const methodIDs = new Set(["chatgpt-browser", "chatgpt-headless", "chatgpt-token-sharing"])

// The backend accepts each model's full input window, but larger requests use more of the ChatGPT plan. OpenAI's
// default windows for ChatGPT plans are 272k, and 500k from gpt-6.1 on; later models are assumed to keep 500k. Astra
// models stay at 272k in every version.
const legacyInput = 272_000
const currentInput = 500_000

export const OpenAIContextCapsPlugin = define({
  id: "opencode.provider.openai-context-caps",
  effect: Effect.fn(function* (ctx) {
    let signedIn = false

    const load = Effect.fn("OpenAIContextCapsPlugin.load")(function* () {
      const { credential } = yield* storedCredential(ctx, integrationID)
      const previous = signedIn
      signedIn = credential?.type === "oauth" && methodIDs.has(credential.methodID)
      return signedIn !== previous
    })

    yield* load()
    yield* ctx.model.transform((models) => {
      for (const item of models.provider.list()) {
        const openai = item.provider.id === Provider.ID.openai
        for (const model of item.models.values()) {
          const id = model.modelID ?? model.id
          // OpenAI recommends a 500k default input window for GPT-6.1+ Sol and Terra, past the 272k price increase.
          const solTerraID = solTerra.test(id) ? id : solTerra.test(model.id) ? model.id : undefined
          const input =
            openai && signedIn
              ? cap(id)
              : solTerraID && cap(solTerraID) === currentInput
                ? currentInput
                : standardInput(model)
          if (!input || SessionCompaction.inputWindow(model.limit) <= input) continue
          // Mutate via get() instead of list() or update() so untouched models across active providers stay uncloned
          // and models removed by earlier transforms are not recreated as default stubs.
          const draft = models.get(item.provider.id, model.id)
          if (!draft) continue
          const context = Math.min(draft.limit.context || Infinity, input + draft.limit.output)
          draft.limit = { ...draft.limit, input, context }
        }
      }
    })
    yield* ProviderRefresh.onSwitch(integrationID, ProviderRefresh.reloadIfChanged(load(), ctx.provider.reload()))
  }),
} satisfies PluginInternal.InternalPlugin)

// Metered GPT models can be sold through any provider. Use that listing's first price increase.
const gpt = /(^|[/.])gpt-/
const solTerra = /(?:^|[/.])gpt-\d+(?:\.\d+)?-(sol|terra)\b/
function standardInput(model: Model.Info) {
  if (!/^gpt(?:-|$)/.test(model.family ?? "") && !gpt.test(model.id) && !gpt.test(model.modelID ?? "")) return
  const base = model.cost.find((cost) => !cost.tier)
  if (!base) return
  let input = Infinity
  for (const cost of model.cost) {
    if (!cost.tier || cost.tier.size <= 0) continue
    if (
      cost.input <= base.input &&
      cost.output <= base.output &&
      cost.cache.read <= base.cache.read &&
      cost.cache.write <= base.cache.write
    )
      continue
    input = Math.min(input, cost.tier.size)
  }
  return input === Infinity ? undefined : input
}

function cap(apiID: string) {
  const match = apiID.match(/(?:^|[/.])gpt-(\d+)(?:\.(\d+))?/)
  if (!match) return currentInput
  if (apiID.includes("-astra")) return legacyInput
  const major = Number(match[1])
  const minor = Number(match[2] ?? 0)
  return major > 6 || (major === 6 && minor >= 1) ? currentInput : legacyInput
}

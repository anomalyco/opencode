import type { SessionConfigOption } from "@agentclientprotocol/sdk"
import { Schema } from "effect"
import { connect } from "#acp-connection"

const LegacyModels = Schema.Struct({
  currentModelId: Schema.String,
  availableModels: Schema.Array(Schema.Struct({ modelId: Schema.String, name: Schema.String })),
})
const decodeModels = Schema.decodeUnknownSync(LegacyModels)

function choices(option: SessionConfigOption | undefined) {
  if (option?.type !== "select") return []
  return option.options.flatMap((item) => ("options" in item ? item.options : [item]))
}

export async function connectAntigravity(...args: Parameters<typeof connect>) {
  const peer = await connect(...args)
  try {
    const resume = args[4]
    const option = peer.session.configOptions?.find((entry) => entry.category === "model")
    // agy publishes exact model/thinking-level combinations via the legacy model list.
    const published =
      "models" in peer.session && peer.session.models != null ? decodeModels(peer.session.models) : undefined
    const legacy = published !== undefined || resume?.legacy === true
    const nativeModels = choices(option).map((model) => ({ id: model.value, name: model.name }))
    const models = published?.availableModels.map((model) => ({ id: model.modelId, name: model.name })) ?? nativeModels
    if (!resume && !models.length) throw new Error("ACP agent returned no selectable models")
    if (resume && !legacy && option?.type !== "select")
      throw new Error("ACP restored session did not advertise a model selector")
    return {
      ...peer,
      models,
      legacy,
      select: async (id: string) => {
        if ((!resume || published) && !models.some((model) => model.id === id))
          throw new Error(`ACP agent does not offer model ${id}`)
        if (legacy) {
          await peer.extension("session/set_model", { modelId: id })
          return
        }
        if (option?.type !== "select") throw new Error("agy acp did not advertise a model selector")
        const selected = await peer.setConfig(option.id, id)
        const model = selected.configOptions.find((entry) => entry.id === option.id)
        if (model?.type !== "select" || model.currentValue !== id) throw new Error(`agy acp did not select model ${id}`)
      },
    }
  } catch (cause) {
    await peer.close()
    const detail = cause instanceof Error ? cause.message : String(cause)
    throw new Error(`ACP setup failed: ${detail}`, { cause })
  }
}

import { ClientError, isProviderNotFoundError, type ModelRef, type OpenCodeClient } from "@opencode/client/promise"
import { setTimeout } from "node:timers/promises"

// Cold discovery can take 15 seconds to connect, 5 to probe, and 2 to close the peer.
const MODEL_WAIT_TIMEOUT_MS = 25_000
const MODEL_WAIT_POLL_MS = 50

export async function waitForRunModel(
  client: OpenCodeClient,
  directory: string,
  model: ModelRef,
  signal: AbortSignal,
  options?: { timeoutMs?: number; pollMs?: number },
) {
  if (model.providerID !== "antigravity") return
  const deadline = AbortSignal.timeout(options?.timeoutMs ?? MODEL_WAIT_TIMEOUT_MS)
  const waitSignal = AbortSignal.any([signal, deadline])
  const location = { directory }
  const label = `${model.providerID}/${model.id}${model.variant ? `#${model.variant}` : ""}`
  const unavailable = `Model ${label} is unavailable`
  let transportError: ClientError | undefined
  let acp = false
  while (!waitSignal.aborted) {
    try {
      // A configured API provider can use the same ID. Sample the provider before its model catalog.
      const provider = await client.provider
        .get({ providerID: model.providerID, location }, { signal: waitSignal })
        .then((result) => result.data)
        .catch((error: unknown) => {
          if (isProviderNotFoundError(error)) return undefined
          // Earlier servers can expose the model list without this lookup.
          if (error instanceof ClientError && error.reason === "UnsupportedContentType") return undefined
          throw error
        })
      acp = provider?.package === ""
      const listed = await client.model.list({ location }, { signal: waitSignal })
      transportError = undefined
      const offered = listed.data.filter((item) => item.providerID === model.providerID)
      const exact = offered.find((item) => item.id === model.id)
      if (exact) {
        const isAcp = !exact.package && (acp || (!provider && exact.package === ""))
        if (!isAcp || !model.variant || model.variant === "default") return
        if (
          exact.variants?.some(
            (variant) => variant.id === model.variant && typeof variant.settings?.acpModelID === "string",
          )
        )
          return
        throw new Error(`${unavailable}; check agy and its available models`)
      }
      if (provider && (!acp || provider.activation === "disabled")) throw new Error(unavailable)
      // Agy's legacy wire IDs can name a variant directly.
      if (
        offered.some(
          (item) => !item.package && item.variants?.some((variant) => variant.settings?.acpModelID === model.id),
        )
      )
        return
    } catch (error) {
      if (waitSignal.aborted) break
      // Older servers may not expose the catalog endpoint.
      if (error instanceof ClientError && error.reason === "UnsupportedContentType") return
      if (!(error instanceof ClientError) || error.reason !== "Transport") throw error
      transportError = error
    }
    await setTimeout(options?.pollMs ?? MODEL_WAIT_POLL_MS, undefined, { signal: waitSignal }).catch((error) => {
      if (!waitSignal.aborted) throw error
    })
  }
  signal.throwIfAborted()
  if (transportError) throw transportError
  throw new Error(acp ? `${unavailable}; check agy and its available models` : unavailable)
}

import type { Api } from "../../src/api.js"
import { ModelID, ProviderID, type Model, type TransportOptions } from "../../src/effect.js"
import { sourceOf } from "../../src/auth-source.js"

/** A model on `api` for `provider`, as a provider's accessor builds one. */
export const bind = <K extends Exclude<Api.Kind, "language">>(
  api: Api.KindMap[K]["api"],
  provider: string,
  input: { readonly id: string; readonly transport?: TransportOptions },
) =>
  ({
    ...input,
    kind: api.kind,
    id: ModelID.make(input.id),
    provider: ProviderID.make(provider),
    api,
    auth: sourceOf(api.auth),
  }) as Model<K>

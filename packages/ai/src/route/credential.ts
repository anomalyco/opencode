import { Effect } from "effect"
import { handlerOf, type AuthSource } from "../auth-source.js"
import { AIError, AuthenticationError } from "../schema/index.js"
import type { ApiKeyInput } from "../secret.js"
import { Auth } from "./auth.js"

/**
 * The auth a request sends: the call's own key, else the model's source, sent as the API's key header says
 * (`Authorization: Bearer` when the API names none).
 */
export const resolve = (api: Auth.Authentication | undefined, source: AuthSource, key?: ApiKeyInput) => {
  const format = api !== undefined && Auth.isApiKey(api) ? api : Auth.apiKey([])
  if (key !== undefined) return Auth.fromAuthentication({ ...format, env: [] }, key)
  if (source.type === "custom")
    return handlerOf(source) ?? failing("A custom auth source needs the handler its provider made")
  if (source.type === "none") return Auth.none
  if (source.type === "key") return Auth.fromAuthentication({ ...format, env: [] }, source.key)
  return Auth.fromAuthentication({ ...format, env: source.vars })
}

const failing = (message: string) =>
  Auth.custom(() => Effect.fail(new AIError({ reason: new AuthenticationError({ message }) })))

import { Effect } from "effect"
import { handlerOf, type AuthSource } from "../auth-source.js"
import { AIError, AuthenticationError } from "../schema/index.js"
import { Secret } from "../secret.js"
import { Auth } from "./auth.js"

/**
 * The auth a request sends: the call's own key, else the model's source, sent as the API's key header says
 * (`Authorization: Bearer` when the API names none).
 */
export const resolve = (api: Auth.Authentication | undefined, source: AuthSource, key?: string | Secret) => {
  const format = api !== undefined && Auth.isApiKey(api) ? api : Auth.apiKey([])
  if (key !== undefined) return keyed(format, typeof key === "string" ? Secret.make(key) : key)
  if (source.type === "custom")
    return handlerOf(source) ?? failing("A custom auth source needs the handler its provider made")
  if (source.type === "none") return Auth.none
  if (source.type === "key") return keyed(format, source.key)
  return Auth.fromAuthentication({ ...format, env: source.vars })
}

const keyed = (format: Auth.ApiKey, key: Secret) =>
  // A key that went through JSON comes back as the "<redacted>" string, not a `Secret`.
  !(key instanceof Secret) || Secret.isPlaceholder(key)
    ? failing('The API key is the "<redacted>" placeholder a printed key leaves')
    : Auth.fromAuthentication({ ...format, env: [] }, Secret.value(key))

const failing = (message: string) =>
  Auth.custom(() => Effect.fail(new AIError({ reason: new AuthenticationError({ message }) })))

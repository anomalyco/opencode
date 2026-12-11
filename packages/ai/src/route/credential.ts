import { Effect } from "effect"
import { handlerOf, type AuthSource } from "../auth-source.js"
import { AIError } from "../schema/index.js"
import { Secret, type ApiKeyInput } from "../secret.js"
import { Auth } from "./auth.js"

const apiKeyCredential = (source: AuthSource, key?: ApiKeyInput): Auth.Credential | undefined => {
  if (key !== undefined) return Auth.apiKeyCredential([], key)
  if (source.type === "key") return Auth.apiKeyCredential([], source.key)
  if (source.type === "env") return Auth.apiKeyCredential(source.vars)
  return undefined
}

/**
 * The auth a request sends: the call's own key, else the model's source, sent as the API's key header says
 * (`Authorization: Bearer` when the API names none).
 */
export const resolve = (api: Auth.Authentication | undefined, source: AuthSource, key?: ApiKeyInput) => {
  const credential = apiKeyCredential(source, key)
  if (credential !== undefined) {
    if (api !== undefined && !Auth.isApiKey(api) && api.withKey !== undefined) return api.withKey(credential)
    return Auth.fromApiKey(api !== undefined && Auth.isApiKey(api) ? api : Auth.apiKey([]), credential)
  }
  if (source.type === "custom")
    return handlerOf(source) ?? failing("A custom auth source needs the handler its provider made")
  return Auth.none
}

/**
 * The resolved API key for a request: the call's own key, else the model's key or environment variable. Returns
 * `undefined` when no key is configured or when the provider uses non-key auth.
 */
export const resolveApiKey = (source: AuthSource, key?: ApiKeyInput): Effect.Effect<string | undefined, AIError> => {
  const credential = apiKeyCredential(source, key)
  if (credential === undefined) return Effect.succeed(undefined)
  const value = credential.load.pipe(Effect.map(Secret.value))
  if (key === undefined && source.type === "env")
    return value.pipe(
      Effect.catchTag("MissingCredentialError", () => Effect.succeed(undefined)),
      Effect.mapError(Auth.toAIError),
    )
  return value.pipe(Effect.mapError(Auth.toAIError))
}

const failing = (message: string) =>
  Auth.custom(() => Effect.fail(new AIError({ reason: new AIError.Authentication({ message }) })))

import type { Context } from "@opencode/plugin/effect/plugin"
import type { ProviderEditor } from "@opencode/plugin/effect/provider"
import { Effect } from "effect"
import { Identity } from "../../identity.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import { activeCredential } from "./credential-settings.js"

// models.dev's IDs for the provider names gateways put before a model ID, where they differ.
const catalogAliases: Record<string, string> = {
  bedrock: "amazon-bedrock",
  fireworks: "fireworks-ai",
  gemini: "google",
  "opencode-zen": "opencode",
  vertex: "google-vertex",
}
// When the catalog a model ID names doesn't know it, its maker's entry has the limits and capabilities.
const makers = ["openai", "anthropic", "google", "xai", "mistral", "deepseek"]

/**
 * A gateway's URL as entered, for comparing and building request URLs: http(s) only, without its query, hash or
 * trailing slashes, and without `suffix`, the path its clients add to it.
 */
export function gatewayURL(input: unknown, suffix: string) {
  if (typeof input !== "string") return undefined
  const url = URL.parse(input.trim())
  if (!url || (url.protocol !== "http:" && url.protocol !== "https:")) return undefined
  const path = `${url.origin}${url.pathname}`.replace(/\/+$/, "")
  return path.endsWith(suffix) ? path.slice(0, -suffix.length) : path
}

/** A secret's fingerprint for a cache or change key, or an empty string without one. */
export function fingerprint(secret: string | undefined) {
  return secret ? SharedCache.fingerprint(secret) : ""
}

/**
 * What a chat request to a provider authenticates with, for the gateway's other requests such as its model list. A
 * provider that names an identity sends its token, as `Authorization: Bearer` unless a header names the identity, and
 * never a key. Otherwise the active connection's key or sign-in, else `apiKey`, goes in `Authorization: Bearer`.
 * `{identity:<id>}` in header values is filled in either way. `secret` stands for the credential in cache keys: an
 * identity's token changes on every renewal, but the person it names stays the same.
 */
export const chatAuth = Effect.fnUntraced(function* (
  ctx: Context,
  identities: Identity.Interface,
  input: {
    readonly integrationID: string
    readonly identity: string | undefined
    readonly headers: Readonly<Record<string, string>>
    readonly apiKey: string | undefined
  },
): Effect.fn.Return<
  {
    readonly connection: Effect.Success<ReturnType<Context["integration"]["connection"]["active"]>>
    readonly headers: Record<string, string>
    readonly secret: string
  },
  Identity.Error
> {
  const named = input.identity
  if (named) {
    const token = yield* identities.token(named)
    const headers = (yield* identities.headers(input.headers)) ?? {}
    return {
      connection: undefined,
      headers: Identity.referenced(input.headers).has(named) ? headers : Identity.bearer(headers, token),
      secret: `identity:${named}`,
    }
  }
  const active = yield* activeCredential(ctx, input.integrationID)
  const key =
    active.credential?.type === "key"
      ? active.credential.key
      : active.credential?.type === "oauth"
        ? active.credential.access
        : input.apiKey
  const headers = (yield* identities.headers(input.headers)) ?? {}
  return {
    connection: active.connection,
    headers: key ? Identity.bearer(headers, key) : headers,
    // A sign-in's token changes on every renewal too.
    secret: active.credential?.type === "oauth" ? "sign-in" : fingerprint(key),
  }
})

/**
 * A gateway's model ID's entry on models.dev, from the catalog a `<provider>/` prefix names, then the model makers'.
 * A Portkey-style `@<slug>/` prefix names no catalog. `self`, the gateway's own provider, is never looked in.
 */
export function catalogModel(editor: ProviderEditor, id: string, self: string) {
  const slash = id.indexOf("/")
  const prefix = slash > 0 && !id.startsWith("@") ? id.slice(0, slash) : undefined
  const bare = slash > 0 ? id.slice(slash + 1) : id
  const own = prefix ? (catalogAliases[prefix] ?? prefix) : undefined
  const catalogs = [...(own ? [own] : []), ...makers.filter((maker) => maker !== own)].filter((item) => item !== self)
  return [id, bare]
    .flatMap((candidate) => catalogs.map((catalog) => editor.get(Provider.ID.make(catalog))?.models.get(candidate)))
    .find((model) => model !== undefined && model.enabled)
}

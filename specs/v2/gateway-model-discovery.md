# Gateway model discovery

Status: **Draft proposal, for review.** Nothing is implemented. It adds a new config field,
`providers.<id>.discovery`, which needs maintainer approval before any code lands; the field's shape is still open (see
[Config](#config)).

Companion to [Identities](./identities.md). Related: #40524, #55354, #57161, #68132, #48938, #58122.

## Problem

[Identities](./identities.md) lets a company point opencode at its in-house AI gateway and sign in once. The person
still has to list every model the gateway serves, by hand, with its limits and capabilities. Gateways already know
what they serve: almost all of them answer an OpenAI-style `GET /v1/models`, and some (LiteLLM, OpenRouter, vLLM) add
limits, modalities and prices to it.

Today only dedicated plugins discover models: LiteLLM, Kong and Portkey (`packages/core/src/plugin/provider/`). Each
reimplements the same 150 to 250 lines: folding the provider's config into the auth chat would send, resolving an
identity's token and `{identity:<id>}` headers, dropping models when the identity is signed out, fingerprinting a
cache key, refreshing on config, credential and identity changes, and matching IDs against models.dev. An in-house
gateway gets none of it.

## Goals

- Any custom provider can discover its models by declaring how, with no plugin.
- Discovery authenticates exactly as chat does, through one shared code path.
- Text-only and tool-less models never break a session because discovery guessed their capabilities.
- Gateway plugins become thin wrappers over the same primitive.

## Non-Goals

- Choosing the inference API per model (Responses vs Chat Completions), output budgets, gateway-chosen request
  defaults (the larger contract in #55354 / #53713). These can extend the metadata mapping later.
- Reconciling models.dev providers (OpenAI, Zen, OpenRouter) with their own `/models` (#40524's broader half). The
  primitive should serve that later; this draft covers custom and gateway providers.
- Local runtimes: Ollama, LM Studio and vLLM keep their own discovery (`local.ts`).
- Gateway budgets and usage reporting.

## Example

Acme runs an in-house OpenAI-compatible gateway at `https://ai.acme.com/v1` that accepts Okta access tokens. This
uses Option B below, the recommended shape.

### Config

IT ships this in managed config or `/.well-known/opencode`:

```jsonc
{
  "identities": {
    "acme": {
      "type": "oidc",
      "name": "Acme SSO",
      "issuer": "https://acme.okta.com/oauth2/default",
      "client_id": "0oa1b2c3d4",
      "scope": "openid profile offline_access ai.use",
    },
  },
  "providers": {
    "acme-ai": {
      "name": "Acme AI",
      "package": "@opencode/ai/providers/openai-compatible",
      "settings": { "baseURL": "https://ai.acme.com/v1" },
      "identity": "acme",
      // New: read the model list from GET https://ai.acme.com/v1/models.
      "discovery": true,
      // Only what discovery can't know: Acme's own fine-tune isn't on models.dev.
      "models": {
        "acme-coder": { "name": "Acme Coder", "limit": { "context": 131072, "output": 16384 } },
      },
    },
  },
}
```

Without `discovery`, IT would have to list every model under `models` with its limits and capabilities, and update
the config each time the gateway adds one.

### What the gateway returns

After the person signs in with Acme SSO, opencode sends the same request chat would, with the identity's token:

```http
GET /v1/models HTTP/1.1
Host: ai.acme.com
Authorization: Bearer <Acme SSO access token>
Accept: application/json
```

```json
{
  "object": "list",
  "data": [
    { "id": "openai/gpt-6-astra", "object": "model", "owned_by": "openai" },
    { "id": "claude-sonnet-5-5", "object": "model", "owned_by": "anthropic" },
    { "id": "acme-coder", "object": "model", "owned_by": "acme" },
    { "id": "text-embedding-3-small", "object": "model", "owned_by": "openai" }
  ]
}
```

Plain OpenAI format: IDs only, no limits or capabilities.

### What opencode shows

`/models` lists three Acme AI models:

| Model                        | Name              | Context / input / output      | Input       | Reasoning variants | Metadata from                                        |
| ---------------------------- | ----------------- | ----------------------------- | ----------- | ------------------ | ---------------------------------------------------- |
| `acme-ai/openai/gpt-6-astra` | GPT-6 Astra       | 1,050,000 / 922,000 / 128,000 | text, image | low ... max        | models.dev `openai/gpt-6-astra`, found by its prefix |
| `acme-ai/claude-sonnet-5-5`  | Claude Sonnet 5.5 | 1,000,000 / - / 128,000       | text, image | low ... max        | models.dev `anthropic/claude-sonnet-5-5`             |
| `acme-ai/acme-coder`         | Acme Coder        | 131,072 / - / 16,384          | text        | none               | Config, then defaults (tools on, text-only)          |

- `text-embedding-3-small` isn't shown: models.dev says it's an embedding model.
- Requests send the gateway's own ID (`openai/gpt-6-astra`), not models.dev's.
- Input is narrowed to what the OpenAI-compatible package sends: models.dev's PDF input for GPT-6 Astra and Claude is
  dropped, as Kong does today.
- No prices: models.dev's aren't copied (see Open questions), so cost shows as unknown unless config sets `cost`.

### Over time

| What happens                                        | What opencode shows                                                                                       |
| --------------------------------------------------- | --------------------------------------------------------------------------------------------------------- |
| Before the first sign-in                            | Only `acme-coder`, from config. Choosing it asks to sign in to Acme SSO.                                  |
| Gateway adds `openai/gpt-6.2-sol`                   | Appears within 10 minutes, at the next sign-in or config change, or on `opencode models --refresh`.       |
| Gateway is down or answers 502                      | The last list stays. One warning in the log; `/connect` shows the error under Acme AI.                    |
| Gateway answers 403 for this person                 | The last list stays; chat shows the gateway's refusal.                                                    |
| Person signs out of Acme SSO, or the sign-in lapses | Discovered models disappear at once; `acme-coder` stays and asks to sign in, as before the first sign-in. |
| Another person signs in on the same machine         | Their own list, fetched fresh, never the previous person's.                                               |
| IT changes `baseURL` to another gateway             | The old list is cleared before the new one loads.                                                         |

## Primitives beyond identities

1. **Discovery source** on a provider: where its model list comes from and in which format. The main proposal below.
2. **Provider request auth**: one Core function returning the URL root and headers a request to a provider carries,
   factored out of `ModelResolver.prepare` (`packages/core/src/model-resolver.ts`). Discovery, chat and gateway plugins
   all call it, instead of the three copies of `requestAuth` that exist now. `gateway.ts` (#70161) already shares their
   URL and fingerprint helpers.
3. **Catalog matching**: look up a gateway's model ID (`gpt-5.2`, `openai/gpt-5.2`, `@team-openai/gpt-5.2`) in
   models.dev, so metadata the gateway doesn't send still arrives. Today Kong and Portkey each have their own.
4. Smaller, listed for completeness, not designed here: a saved key in a header other than `Authorization` (Kong's
   `apikey`, Portkey's `x-portkey-api-key`) without a plugin, for example a `{key}` placeholder in `headers`; showing a
   gateway's own refusal message (`error.message` / `message`) instead of a bare 401/403; retrying once after a 401
   with a renewed identity token (already "not yet" in Identities).

## Config

All options live on `providers.<id>`, because the provider is the unit that owns auth, `baseURL` and package.
Discovered models merge under the configured `models`, which still win field by field.

### Option A: boolean (#68132)

```jsonc
{ "providers": { "acme-ai": { "discovery": true, "settings": { "baseURL": "https://ai.acme.com/v1" } } } }
```

`GET {baseURL}/models`, OpenAI format only.

- Simplest to document and to deliver through managed config.
- No way to name another path (`/v1/model/info`, a route that serves the list elsewhere) or format, so LiteLLM-style
  metadata needs a plugin again. Growing it later means widening `boolean` to a union anyway.

### Option B: `true` or a typed object (recommended)

```jsonc
{
  "providers": {
    "acme-ai": {
      "name": "Acme AI",
      "package": "@opencode/ai/providers/openai-compatible",
      "settings": { "baseURL": "https://ai.acme.com/v1" },
      "identity": "acme",
      "discovery": {
        "type": "openai", // "openai" | "litellm"; later "anthropic"
        "url": "https://ai.acme.com/v1/models", // default: {baseURL}/models, or {root}/v1/model/info for litellm
        "match": "models.dev", // "models.dev" (default) | false | ["openai", "anthropic"]: catalogs to look IDs up in, in order
      },
    },
  },
}
```

`"discovery": true` means `{ "type": "openai" }`. `type` mirrors `identities` entries.

- One field covers both formats in the wild and names an endpoint that isn't next to `baseURL`.
- `url` is resolved against `baseURL` when relative (`"/model/info"`), and must be on the same origin as `baseURL` unless
  the config that sets it is trusted: discovery sends the same credential as chat, so it must not be a way to send a
  token elsewhere (the same trust question Identities lists for `.well-known`).
- `match` only chooses a metadata source; it never adds a model the gateway didn't list.
- Deliberately absent: `interval` (the shared cache's interval applies), `headers` (chat's apply), `only`/`authoritative`
  (see Open questions).

### Option C: top-level `catalogs`, referenced by providers

```jsonc
{
  "catalogs": { "acme": { "type": "litellm", "url": "https://ai.acme.com/v1/model/info", "identity": "acme" } },
  "providers": {
    "acme-openai": { "catalog": { "id": "acme", "filter": { "owned_by": "openai" } } },
    "acme-anthropic": { "catalog": { "id": "acme", "filter": { "owned_by": "anthropic" } } },
  },
}
```

- One fetch can feed several providers, for a gateway that exposes OpenAI and Anthropic routes behind one list.
- Auth becomes ambiguous: a catalog needs its own identity or key, separate from the providers it feeds, so the
  "authenticates exactly as chat" rule no longer holds by construction. More config, more failure states, and the
  split-by-route case is rare. Rejected for now; Option B can grow a `filter` if it comes up.

## Protocols

| `type`      | Request                                   | Reads                                                                                                                                                                                                                                                                   |
| ----------- | ----------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `openai`    | `GET {url}`                               | `data[].id` (required). Optional, when present: LiteLLM's `mode`, `max_input_tokens`, `max_output_tokens`; vLLM's `max_model_len`; OpenRouter's `context_length`, `architecture.input_modalities` / `output_modalities`, `supported_parameters` (`tools`, `reasoning`). |
| `litellm`   | `GET {root}/v1/model/info`, else `openai` | `model_name`, `model_info.mode`, limits, `supports_function_calling` / `_vision` / `_pdf_input` / `_reasoning`, per-token prices. Deployments sharing a name are grouped: smallest limits, only capabilities all report.                                                |
| `anthropic` | later (#58122)                            | `data[].id`, `display_name`; `has_more` / `last_id`.                                                                                                                                                                                                                    |

- Paging: follow `has_more` + `last_id` (as `after`), or `total` + `offset` (Portkey), up to 50 pages; stop when a page
  adds nothing.
- A response is accepted when `data` is an array. Entries without a non-empty string `id` are skipped, duplicates
  collapsed. A body that isn't a list fails the load (Kong's catch-all routes answer some paths with HTML).
- `litellm` falls back to `/v1/models` on a non-transient failure, as the LiteLLM plugin does: keys limited to inference
  routes can't read model info.
- The parsers are the existing ones moved into the primitive: LiteLLM's `group`, Portkey's paging, #57161's modality
  reading.

## Auth

Discovery calls the shared provider request auth (primitive 2), so it sends exactly what a chat request to that
provider would:

- A provider that names an `identity` sends its token as `Authorization: Bearer`, unless `{identity:<id>}` appears in a
  header, which then carries it alone. No saved key or `settings.apiKey` is sent alongside.
- Otherwise the active connection: a saved key, or an OAuth sign-in's access token, then the integration's `env`
  variables, then `settings.apiKey`.
- Provider `headers` with `{identity:...}` filled, plus the opencode User-Agent.
- Provider-scoped `http.request` hooks run on the discovery request too, so a plugin that moves the key into another
  header (Kong, Portkey) doesn't repeat it for discovery. Today those hooks are session hooks; running them without a
  session is the one plugin API change this needs (open question).

#68132 reads a connection key or `settings.apiKey` and the raw provider `headers`, so a provider using an identity
sends no token, and a `{identity:acme}` header goes out as the literal text.

## Refresh and caching

- `SharedCache` (global, shared across Locations), keyed by a fingerprint of provider ID, discovery URL, the connection
  key, the secret (`identity:<id>` for an identity, since its token changes on every renewal but names the same person;
  a key's fingerprint otherwise) and the header templates. A new endpoint or account never sees another's list.
- Loads in the background at plugin start and never blocks startup, model lists or chat (AGENTS.md, Plugin Loading).
  Refreshes every `SharedCache.interval` (10 minutes), on `config.updated` / `provider.updated` /
  `integration.updated` when the auth inputs change, on a credential switch of the provider's integration, and on a
  sign-in or sign-out of its identity. `opencode models --refresh` forces it.
- Built on `ProviderRefresh.start`, which already gives: one load at a time, a switch replacing a waiting load, the
  cached list applied at once after a switch while a forced load runs, and results for a no-longer-active connection
  dropped. Providers reload only when the list changed.
- 15-second timeout per request; `SharedCache` retries transient failures three times.

## Metadata mapping

Precedence for each field: configured model > gateway-reported > models.dev match > defaults.

- **Defaults** for a model nothing describes: `tools: true`, `input: ["text"]`, `output: ["text"]`, name = ID, limits
  unknown. Not the schema's custom-model default (`text` + `image`): an image in history sent to a text-only model fails
  every later request (#55309, raised on #57161). #68132 uses that default.
- **Gateway-reported**: as in the protocol table. `input_modalities` `file` maps to `pdf`. Prices only from `litellm`
  (USD per token, converted per million). No OpenRouter `pricing` yet: currencies vary (raised on #57161).
- **models.dev match**: exact ID, then the part after a `provider/` or `@slug/` prefix, looked up in the listed catalogs,
  a named prefix's catalog first, then model makers (`openai`, `anthropic`, `google`, ...). A match supplies name,
  family, limits, capabilities, reasoning variants and release time. Its price is not copied: a gateway may mark up or
  discount (open question). Capabilities are narrowed to what the provider's package carries: for
  `openai-compatible`, text and image in, text out, no freeform tools (as Kong does); PDF only when the gateway
  itself reports it.
- **Non-chat**: dropped when the gateway's `mode` or the match's `type` says so. With neither, kept: LiteLLM omits `mode`
  for real chat models, and a name heuristic (Portkey's `embed|rerank|tts|...`) is a wrapper's call. Users hide the
  rest with `disabled: true`.
- **Reasoning** from `supports_reasoning` / `supported_parameters` / a match becomes variants through `Variant.resolve`.
- Gateway-specific compatibility (Claude's `cacheFormat: "anthropic"` through LiteLLM and Portkey) stays in wrappers or
  provider-level `compatibility` config.

## Availability and failure

| Situation                                     | Discovered models                                      | Configured models |
| --------------------------------------------- | ------------------------------------------------------ | ----------------- |
| Success, including an empty list              | Replaced by the response                               | Stay              |
| Unreachable, timeout, 5xx, malformed body     | Last success for the same cache key, else none         | Stay              |
| 401 / 403 on a saved credential               | Last success kept; connection marked `needs_auth`      | Stay              |
| 401 on an identity's token                    | Token renewed and retried once; then last success kept | Stay              |
| 403 on an identity's token                    | Last success kept                                      | Stay              |
| Identity signed out, or not defined           | Dropped until sign-in (chat would ask for it)          | Stay              |
| Identity or header resolution fails otherwise | Last success kept                                      | Stay              |
| Endpoint, account or identity changes         | Cleared, then the new key's list                       | Stay              |
| No `baseURL` / invalid `url`                  | None, no request                                       | Stay              |

- A 401 still refused after one renewal shows "sign in to <identity> again" under the provider in `/connect`, but doesn't
  sign the identity out: its MCP servers and other providers may still accept the token. A 403 asks for nothing, since
  a new token for the same person wouldn't help. The retry is the 401 retry Identities lists as not yet done. While the
  prompt shows, refreshes retry without renewing again; the prompt clears at the next successful discovery or the
  identity's next sign-in, which refreshes at once.
- A configured model the gateway doesn't list stays: it was asked for explicitly. Hiding it is `only` (open question).
- Each failure logs one warning with the provider ID and HTTP status, never the URL's query or headers. The provider's
  entry in `/connect` shows the last discovery error.

## Gateway plugins

The primitive is a Core module, `ProviderDiscovery`, with a generic internal plugin reading `providers.<id>.discovery`
and an API plugins call:

```ts
ProviderDiscovery.start(ctx, {
  providerID,
  integrationID,
  source: { type: "openai", url },
  match: { catalogs },
  // Optional: per-model adjustments after the shared mapping.
  model: (item, model) => {},
})
```

| Plugin  | Keeps                                                                                                        | Moves to the primitive                                           |
| ------- | ------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------- |
| Kong    | Integration, URL form, `apikey` hook, refusal messages                                                       | Auth fold, refresh, cache key, `/models` fetch, catalog `lookup` |
| Portkey | Integration, cloud default URL, `x-portkey-api-key` hook, slug `names`, non-chat regex, Claude `cacheFormat` | Auth fold, refresh, paging, `needs_auth` status, catalog match   |
| LiteLLM | Browser sign-in (OAuth), team names, Claude `cacheFormat`                                                    | Auth fold, refresh, `/v1/model/info` parsing (`type: "litellm"`) |

Kong and Portkey become thin wrappers: what remains is what makes them a named integration in `/connect` and their
header placement. Kong's discovery is already plain `openai` with catalog matching; if primitive 4's `{key}` placeholder
lands, an in-house Kong route needs no plugin at all. LiteLLM keeps more, for its sign-in. Each migration is its own PR,
checked against its plugin's existing tests.

## Rollout

1. Shared provider request auth, used by `ModelResolver.prepare` and the three plugins. No behavior change.
2. `ProviderDiscovery` with `type: "openai"`, the `discovery` config field (`true` or object), safe defaults, the
   modality/limit fields and models.dev matching, behind a `gateway_models` flag (#68132's name).
3. `type: "litellm"`; migrate Kong, then Portkey, then LiteLLM's discovery.
4. Ship: delete the flag. Document in `providers.mdx` ("Gateway model discovery") and `enterprise.mdx` next to identities,
   and drop "Model discovery" from the Identities spec's non-goals.

## Prior work

- **#68132** (Kerry Lu, LiteLLM, open): opt-in `discovery: true`, `SharedCache`, stale-response guard, good tests. IDs
  only; custom-model defaults (`text` + `image`); no identity token or `{identity:}` headers; no sign-out handling; not
  reusable by plugins.
- **#57161** (open): on by default for every OpenAI-compatible custom provider; reads modalities and
  `supported_parameters`; text-only by default. Default-on probes routes that answer 400/404 (most Kong routes) and
  sends credentials to endpoints nobody asked to list; opt-in suits managed config just as well.
- **#53713** (closed) / **#55354**: a full gateway contract with request defaults and output budgets, and an
  authoritative catalog that hides configured models. Too broad for one step; its field names inform later metadata.

## Open questions

- `only: true`: should a successful list hide configured models it doesn't name (#53713's authoritative catalog)?
  Useful when IT ships a model list in managed config that outlives the gateway's.
- Running provider-scoped `http.request` hooks outside a session, or a separate `discovery.request` hook.
- Copy models.dev prices for matched models? Pass-through gateways would get correct costs; marked-up ones wrong costs.
- Should `.well-known/opencode`-delivered config be allowed to set a cross-origin `url`?
- Is `discovery` the right name next to `identity`, or `models: { from: ... }`?

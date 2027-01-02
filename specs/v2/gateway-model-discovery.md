# Gateway model discovery

Status: **Shipped**, without a flag: `discovery: { format, path? }` with the `openai`, `openrouter`, `litellm`
and `llamacpp` formats works in releases. Everything listed under [Open questions](#open-questions) is still
undecided. User docs: `services/site/src/docs/content/providers.mdx` ("Gateway model discovery").

Companion to [Identities](./identities.md). Related: #40524, #55354, #57161, #68132, #48938, #58122.

## Problem

[Identities](./identities.md) lets a company point opencode at its in-house AI gateway and sign in once. The person
still has to list every model the gateway serves, by hand, with its limits and capabilities. Gateways already know
what they serve: almost all of them answer an OpenAI-style `GET /v1/models`, and some (LiteLLM, OpenRouter, vLLM) add
limits, modalities and prices to it.

Today only dedicated plugins discover models: LiteLLM, Kong, Portkey and Bifrost
(`packages/core/src/plugin/provider/`). Each reimplements the same 150 to 250 lines: folding the provider's config
into the auth chat would send, resolving an identity's token and `{identity:<id>}` headers, dropping models when the
identity is signed out, fingerprinting a cache key, refreshing on config, credential and identity changes, and matching
IDs against models.dev. An in-house gateway gets none of it.

## Goals

- Any custom provider can discover its models by declaring how, with no plugin.
- Discovery authenticates exactly as chat does, through one shared code path.
- Text-only and tool-less models never break a session because discovery guessed their capabilities.
- Gateway plugins become thin wrappers over the same primitive.

## Non-Goals

- Choosing the inference API per model (Responses vs Chat Completions), output budgets, gateway-chosen request
  defaults (the larger contract in #55354 / #53713). These can extend the metadata mapping later.
- Reconciling models.dev providers (OpenAI, Zen, OpenRouter) with their own `/models` (#40524's broader half). The
  primitive should serve that later; this spec covers custom and gateway providers.
- Local runtimes: Ollama, LM Studio and vLLM keep their own discovery (`local.ts`).
- Gateway budgets and usage reporting.

## Example

Acme runs an in-house OpenAI-compatible gateway at `https://ai.acme.com/v1` that accepts Okta access tokens. This
uses the shape proposed under [Config](#config).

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
      // New: read the model list from GET https://ai.acme.com/v1/models, an OpenAI-style list next to the base URL.
      "discovery": { "format": "openai" },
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
   all call it, instead of the four copies of `requestAuth` that exist now. `gateway.ts` (#70161) already shares their
   URL and fingerprint helpers.
3. **Catalog matching**: look up a gateway's model ID (`gpt-5.2`, `openai/gpt-5.2`, `@team-openai/gpt-5.2`) in
   models.dev, so metadata the gateway doesn't send still arrives. Today Kong, Portkey and Bifrost each have their own.
4. Smaller, listed for completeness, not designed here: a saved key in a header other than `Authorization` (Kong's
   `apikey`, Portkey's `x-portkey-api-key`, Bifrost's `x-bf-vk`) without a plugin, for example a `{key}` placeholder in `headers`; showing a
   gateway's own refusal message (`error.message` / `message`) instead of a bare 401/403; retrying once after a 401
   with a renewed identity token (already "not yet" in Identities).

## Config

### Proposed shape

```jsonc
{
  "providers": {
    "acme-ai": {
      "settings": { "baseURL": "https://ai.acme.com/v1" },
      "discovery": {
        // Required. How to read the response; see Formats.
        "format": "openai",
        // Optional. The URL path on the baseURL's host, not appended to its path: this is https://ai.acme.com/models.
        // Defaults to a path next to the base URL, here https://ai.acme.com/v1/models.
        "path": "/models",
      },
    },
  },
}
```

- `format` is required and has no default. The config says what it expects the gateway to answer, so a wrong format
  fails visibly (no models, an error in `/connect`) instead of quietly reading the wrong fields.
- `path` is the URL path on the host of `settings.baseURL`, not appended to the base URL's path: with
  `https://ai.acme.com/v1`, `/models` is `https://ai.acme.com/models` and `/v1/models` is `https://ai.acme.com/v1/models`.
  It starts with `/` and may carry a query (`/v1/models?team=coding`). Discovery can't reach another host
  by construction, so it never sends the provider's credential anywhere chat doesn't.
- Without `path`, `openai` and `openrouter` use the baseURL's path plus `/models` (where OpenAI clients look), and
  `litellm` the baseURL's path without a trailing `/v1`, plus `/v1/model/info`.
- `path`, not `url`: a path keeps the login on the base URL's host and follows `baseURL` when it differs per
  environment.
- No `match` field. Details the gateway doesn't report always come from models.dev by model ID, as elsewhere in
  OpenCode: the ID with or without a `provider/` prefix, plus the provider-name aliases. Your `models` config overrides
  them.
- Nothing else in the first version: auth and headers are chat's, the refresh interval is fixed, and filtering is
  per-model `disabled: true`. The alternatives below say why.
- `format` is the discriminator of a schema union, so a later format can add its own fields without touching the
  others.
- No `discovery` means no discovery, unless a gateway plugin discovers by default (open question 8).

### Alternatives

| Shape                                                | For                                                                       | Against                                                                                                                     | Verdict                                            |
| ---------------------------------------------------- | ------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------- |
| `discovery: true` only (#68132)                      | Simplest to write and document                                            | Says neither format nor path; can't express LiteLLM, a Kong route or a non-default path; must widen to a union later anyway | No                                                 |
| `true` as shorthand for `{ "format": "openai" }`     | One line for the commonest gateway                                        | Hides the format, which is the ambiguity the review raised. Adding a shorthand later is compatible; removing one isn't      | Not now; revisit once formats settle               |
| Explicit object, `format` required                   | Every choice visible in config; grows by adding fields per format         | Slightly longer                                                                                                             | **Proposed**                                       |
| Per-format keys: `discovery: { "litellm": { ... } }` | Per-format options; several formats at once                               | Two ways to say which format; a union on `format` already gives per-format fields                                           | No                                                 |
| `url` instead of `path`                              | Can name a separate catalog service                                       | Can send the credential to another host; repeats the host, so it breaks when `baseURL` differs per environment              | **Decided**: `path`                                |
| Own auth: `discovery.headers`, `discovery.identity`  | Admin-only endpoints, such as LiteLLM `/model/info` with a master key     | Lists models the person can't call; a second secret in config; breaks "authenticates like chat"                             | No                                                 |
| `discovery.interval`                                 | Gateways whose list changes often                                         | More load from every client; the shared cache already dedups, and `opencode models --refresh` exists                        | Fixed 10 minutes; add if asked                     |
| `include` / `exclude` globs                          | Hide embeddings or another team's aliases without listing each            | Another matching language; a gateway can already scope the list per key                                                     | Per-model `disabled: true` first; open question 10 |
| Top-level `catalogs` map that providers reference    | One fetch feeds several providers (OpenAI and Anthropic routes, one list) | Discovery needs its own credential, separate from chat's; more config and failure states for a rare case                    | No                                                 |

## Formats

A format is how OpenCode reads one gateway's answer: the request, the fields it trusts, and how it pages. Names are
fixed in Core; see open questions 1 and 4.

| `format`     | Default path                                                                        | Reads                                                                                                                                                                                 | Paging                 | Gateways                                                  |
| ------------ | ----------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------- | --------------------------------------------------------- |
| `openai`     | `{baseURL path}/models`                                                             | `data[].id` only. Everything else comes from models.dev or defaults.                                                                                                                  | `has_more` + `last_id` | In-house proxies, Kong routes, Portkey, vLLM, most others |
| `openrouter` | `{baseURL path}/models`                                                             | `id`, `context_length`, `max_input_tokens`, `max_output_tokens`, `architecture.input_modalities` / `output_modalities`, `supported_parameters`, `pricing` (USD per token, as strings) | `next_page_token`      | OpenRouter-shaped lists: Bifrost, OpenRouter              |
| `litellm`    | `{baseURL path without /v1}/v1/model/info`, falling back to `{baseURL path}/models` | `model_name`, `model_info.mode`, limits, `supports_function_calling` / `_vision` / `_pdf_input` / `_reasoning`, per-token prices. Deployments sharing a name are grouped.             | None                   | LiteLLM                                                   |
| `llamacpp`   | `{baseURL path}/models`, then `{baseURL path without /v1}/props` per loaded model   | `id`, `meta.n_ctx` or `context_length`, `architecture`, `chat_template_caps.supports_tools` / `reasoning_effort_levels`.                                                              | None                   | llama.cpp's `llama-server`                                |

- A response is accepted when `data` is an array. Entries without a non-empty string `id` are skipped, duplicates
  collapsed. A body that isn't a list fails the load (Kong's catch-all routes answer some paths with HTML).
- Decoders ignore fields they don't know and treat a missing field as unknown, never as `false`.
- Paging stops after 50 pages or a page that adds nothing.
- `llamacpp` is read again at each step's first output, since a router settles a model's context, tools and efforts when
  it loads it. An unloaded model keeps its last known values.
- `litellm` falls back to the plain list on a non-transient failure, as the LiteLLM plugin does: keys limited to
  inference routes can't read model info.
- The decoders are the existing ones moved into Core: LiteLLM's `group`, Bifrost's `Listed` and paging, #57161's
  modality reading.
- Candidates for later: `anthropic` (`display_name`, `has_more`; #58122), `portkey` (`total` + `offset` paging, `slug`
  and `canonical_slug` for matching). Until then Portkey reads as `openai`, with its paging and slugs in its plugin.

## Auth

Discovery calls the shared provider request auth (primitive 2), so it sends exactly what a chat request to that
provider would:

- A provider that names an `identity` sends its token as `Authorization: Bearer`, unless `{identity:<id>}` appears in a
  header, which then carries it alone. No saved key or `settings.apiKey` is sent alongside.
- Otherwise the active connection: a saved key, or an OAuth sign-in's access token, then the integration's `env`
  variables, then `settings.apiKey`.
- Provider `headers` with `{identity:...}` filled, plus the opencode User-Agent.
- Provider-scoped `http.request` hooks run on the discovery request too, so a plugin that moves the key into another
  header (Kong's `apikey`, Portkey's `x-portkey-api-key`, Bifrost's `x-bf-vk`) doesn't repeat it for discovery. Today
  those hooks are session hooks; running them without a session is the one plugin API change this needs (open
  question 13).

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
- 15-second timeout per request; `SharedCache` retries transient failures three times. Its `keep` option keeps the last
  list through any failure except a refused saved key, so a key revoked after an earlier success still asks for a new
  one, as the four gateway plugins do.

## Metadata mapping

Precedence for each field: configured model > gateway-reported > models.dev match > defaults.

- **Defaults** for a model nothing describes: `tools: true`, `input: ["text"]`, `output: ["text"]`, name = ID, limits
  unknown. Not the schema's custom-model default (`text` + `image`): an image in history sent to a text-only model fails
  every later request (#55309, raised on #57161). #68132 uses that default.
- **Gateway-reported**: as in the [Formats](#formats) table. `input_modalities` `file` maps to `pdf`. Prices only from
  `litellm` and `openrouter`, which both define USD per token (converted per million). Bifrost bills budgets by them, so
  they win over models.dev's.
- **models.dev match**: exact ID, then the part after a `provider/` or `@slug/` prefix, looked up in the catalogs,
  a named prefix's catalog first, then model makers (`openai`, `anthropic`, `google`, ...). A match supplies name,
  family, limits, capabilities, reasoning variants and release time. Its price is not copied: a gateway may mark up or
  discount (open question 6). Capabilities are narrowed to what the provider's package carries: for
  `openai-compatible`, text and image in, text out, no freeform tools (as Kong does); PDF only when the gateway
  itself reports it.
- **Non-chat**: dropped when the gateway's `mode` or the match's `type` says so. With neither, kept: LiteLLM omits `mode`
  for real chat models, and a name heuristic (Portkey's `embed|rerank|tts|...`) is a wrapper's call. Users hide the
  rest with `disabled: true`.
- **Reasoning** from `supports_reasoning` / `supported_parameters` / a match becomes variants through `Variant.resolve`.
- Gateway-specific compatibility (Claude's `cacheFormat: "anthropic"` through LiteLLM, Portkey and Bifrost) stays in
  wrappers or provider-level `compatibility` config.

## Availability and failure

| Situation                                     | Discovered models                                      | Configured models |
| --------------------------------------------- | ------------------------------------------------------ | ----------------- |
| Success, including an empty list              | Replaced by the response                               | Stay              |
| Unreachable, timeout, 5xx, malformed body     | Last success for the same cache key, else none         | Stay              |
| 401 / 403 on a saved credential               | Dropped until a new key works; connection `needs_auth` | Stay              |
| 401 on an identity's token                    | Token renewed and retried once; then last success kept | Stay              |
| 403 on an identity's token                    | Last success kept                                      | Stay              |
| Identity signed out, or not defined           | Dropped until sign-in (chat would ask for it)          | Stay              |
| Identity or header resolution fails otherwise | Last success kept                                      | Stay              |
| Endpoint, account or identity changes         | Cleared, then the new key's list                       | Stay              |
| No `baseURL` / invalid `path`                 | None, no request                                       | Stay              |

- A 401 still refused after one renewal shows "sign in to <identity> again" under the provider in `/connect`, but doesn't
  sign the identity out: its MCP servers and other providers may still accept the token. A 403 asks for nothing, since
  a new token for the same person wouldn't help. The retry is the 401 retry Identities lists as not yet done. While the
  prompt shows, refreshes retry without renewing again; the prompt clears at the next successful discovery or the
  identity's next sign-in, which refreshes at once.
- A configured model the gateway doesn't list stays: it was asked for explicitly. Hiding it is open question 10.
- Each failure logs one warning with the provider ID and HTTP status, never the URL's query or headers. The provider's
  entry in `/connect` shows the last discovery error.

## Gateway plugins

The primitive is a Core module, `ProviderDiscovery`, with a generic internal plugin reading `providers.<id>.discovery`
and an API plugins call with their own defaults:

```ts
ProviderDiscovery.start(ctx, {
  providerID,
  integrationID,
  discovery: { format: "openrouter", path: "/v1/models" },
  // Optional: per-model adjustments after the shared mapping.
  model: (item, model) => {},
})
```

| Plugin  | Discovery it would declare                                                                           | What stays in the plugin                                                                                                                                | Config only, without the plugin?                                                      |
| ------- | ---------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| LiteLLM | `{ "format": "litellm" }`                                                                            | Browser sign-in (OAuth with PKCE), team names, Claude `cacheFormat`                                                                                     | No, for the sign-in. An in-house LiteLLM behind an identity needs only config.        |
| Kong    | None by default. `{ "format": "openai", "path": "/<route>/models" }` when the operator routes a list | `/connect` entry and URL form, the `apikey` header, refusal messages and the body-size hint                                                             | Nearly: with a `{key}` header placeholder (primitive 4) and generic refusal messages. |
| Portkey | `{ "format": "openai", "path": "/v1/models" }`, later `"portkey"`                                    | Cloud default URL, `x-portkey-api-key`, offset paging and slug matching until a `portkey` format exists, the non-chat name filter, Claude `cacheFormat` | No: its matching rules are Portkey's.                                                 |
| Bifrost | `{ "format": "openrouter", "path": "/v1/models" }`                                                   | `x-bf-vk` header, provider-name aliases (`gemini` is `google`, `bedrock` is `amazon-bedrock`), the non-chat name filter, Claude `cacheFormat`           | Partly: aliases could move to the shared lookup (open question 12).                   |

- A `discovery` object in config overrides the plugin's default field by field; `false` turns it off (open question 8).
- What every plugin loses is the same block: folding config into chat's auth, identity handling, cache keys, refresh
  triggers, the fetch and catalog lookup. Each migration is its own PR, checked against the plugin's existing tests.

## Rollout

1. Done: the generic plugin (`packages/core/src/plugin/provider/discovery.ts`) with the `openai`, `openrouter` and
   `litellm` formats, the `discovery` object, safe defaults and models.dev matching. Chat's auth for discovery is the shared `chatAuth` in `gateway.ts`, next to the shared models.dev lookup.
   For an identity it sends `Identity.requestHeaders`, the rule chat (`ModelResolver.prepare`) and the four gateway
   plugins already follow (#71244). A refused saved key asks for a new one even after an earlier success (#71237).
   Not yet: renewing an identity's token after a 401 (Identity has no forced renewal), the `/connect` status line, and
   running provider `http.request` hooks on discovery requests.
2. Move the rest of chat's and the four gateway plugins' auth (the active connection, `env`, `settings.apiKey`) onto
   `chatAuth`, so each has one `requestAuth` instead of its own. No behavior change.
3. Migrate Bifrost and Kong's discovery onto the generic plugin, then Portkey, then LiteLLM's. Done for LiteLLM's
   model list: the LiteLLM plugin fetches and decodes it with the generic plugin's `litellm` format (`fetchModels` in
   `discovery.ts`). Its sign-in, auth, refresh and the way it maps the list onto models (capabilities off unless
   reported, Claude `cacheFormat`) stay in the plugin. Not yet: Bifrost, Kong and Portkey.
4. Done, ahead of 2 and the rest of 3: the `gateway_discovery` flag is gone. Documented in `providers.mdx` ("Gateway
   model discovery") and `enterprise.mdx` next to identities, and "Model discovery" is out of the Identities spec's
   non-goals.

## Prior work

- **#70178** (merged): the Bifrost plugin, a fourth copy of the same discovery block, reading an OpenRouter-shaped
  list with `next_page_token` paging.
- **#68132** (Kerry Lu, LiteLLM, open): opt-in `discovery: true`, `SharedCache`, stale-response guard, good tests. IDs
  only; custom-model defaults (`text` + `image`); no identity token or `{identity:}` headers; no sign-out handling; not
  reusable by plugins.
- **#57161** (open): on by default for every OpenAI-compatible custom provider; reads modalities and
  `supported_parameters`; text-only by default. Default-on probes routes that answer 400/404 (most Kong routes) and
  sends credentials to endpoints nobody asked to list; opt-in suits managed config just as well.
- **#53713** (closed) / **#55354**: a full gateway contract with request defaults and output budgets, and an
  authoritative catalog that hides configured models. Too broad for one step; its field names inform later metadata.

## Open questions

1. **Future formats.** Portkey, Bifrost, Anthropic, Gemini and others each answer differently. Options: a closed list
   in Core, one decoder per format, added by PR; formats registered by plugins
   (`ctx.provider.discovery.format(name, decode)`) and named from config; a declarative field mapping in config
   (`fields: { context: "context_length" }`). Recommendation: a closed list now, with plugin-registered formats as the
   way to extend it. A mapping language is a lot of surface to support for gateways that can already emit one of three
   shapes.
2. **Custom endpoints.** Decided: `path`, the URL path on the baseURL's host, not a full `url`, so the login can't go
   to another host and the list follows `baseURL`.
3. **Absolute vs relative URLs.** Options: relative only; absolute on the same origin, normalized to a path; any
   origin from trusted (managed) config only; any origin. Recommendation: relative only at first. Accept a same-origin
   absolute URL if people keep writing one. A cross-origin catalog only from managed config, never from a repository
   or `.well-known/opencode`, since it would carry the person's token.
4. **Versioning format names.** Options: unversioned names with tolerant decoders, a new name only on an incompatible
   change (`litellm-v2`); a version suffix (`openai@1`); a separate `version` field. Recommendation: unversioned.
   Gateways add fields far more often than they break them, and tolerant decoders absorb additions.
5. **Multiple endpoints.** IDs from one path and metadata from another, or two gateways' lists merged. Options: one
   source per provider, a format may make several requests (as `litellm` does); an array of sources merged in order.
   Recommendation: one source. The schema can widen from an object to object-or-array later without breaking configs.
6. **How capabilities are filled.** Order: config, then the gateway, then models.dev, then safe defaults (tools on,
   text-only). Options for models nobody describes: those defaults; a provider-wide `discovery.defaults` for discovered
   models; the schema's custom-model default (text and image). Recommendation: safe defaults, and `discovery.defaults`
   if in-house gateways ask for it ("all our models take images"). Related: whether to copy models.dev prices for
   matched models. Portkey and Bifrost do today; this spec doesn't, because a gateway may mark up or discount.
7. **Boolean shorthand.** Should `discovery: true` come back later as `{ "format": "openai" }`? Recommendation: decide
   after the first release, from how configs in the wild look.
8. **Turning discovery off, and plugin defaults.** LiteLLM, Portkey and Bifrost discover without being asked. Options:
   `discovery: false` turns it off and an object overrides the plugin's defaults field by field; plugins ignore
   `discovery`. Recommendation: the first, so one field means the same thing on every provider.
9. **Paging.** Options: each format names its paging (proposed); follow whatever paging fields a response carries.
   Recommendation: per format. Detecting paging from the response is the implicit behavior this revision removes.
10. **Filtering.** Options: per-model `disabled: true` (exists); `exclude` / `include` globs; `only: true`, where a
    successful list also hides configured models it doesn't name (#53713's authoritative catalog). Recommendation:
    `disabled` now, `exclude` next if asked. `only` stays undecided: useful when managed config outlives the
    gateway's list, surprising otherwise.
11. **What `/connect` shows.** Options: nothing new; a status line on the provider ("12 models, updated 3 minutes ago",
    or the last error) with a "Refresh models" action; a list of discovered models to hide from there.
    Recommendation: the status line and refresh action. Hiding models stays in the model picker.
12. **Matching aliases.** Bifrost's `gemini/...` is models.dev's `google`. Options: a shared alias table in Core; aliases
    stay in plugins. Recommendation: a shared table, seeded from Bifrost's (the first implementation has it).
13. **Hooks outside a session.** Running provider-scoped `http.request` hooks on discovery requests, or a separate
    `discovery.request` hook.
14. **Naming.** `discovery`, `catalog`, or `models: { from: ... }`. Recommendation: `discovery`, next to `identity`.

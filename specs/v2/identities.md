# Identities

Status: **Shipped**, without a flag, with the parts listed under [Implementation status](#implementation-status) still to do. User docs: `services/site/src/docs/content/enterprise.mdx` ("Company sign-in" and "AI gateways").

## Overview

Companies put their AI traffic behind a gateway (LiteLLM, Kong AI Gateway, Portkey, an in-house proxy) and want people to reach it with their company login instead of a shared or personal API key.

Every gateway works the same way from the client's side: get a token from the company's identity provider (Okta, Microsoft Entra ID, Keycloak, Google, ...) and send it with each request. The gateway validates the token and maps its claims to users, teams and budgets. The differences between gateways are on the gateway's side, not in the client.

An **identity** is a named way for opencode to get such a token. Providers and MCP servers refer to it by name. The person signs in once, in `/connect`, and every provider and MCP server that uses the identity starts working.

## Goals

- One config shape for company sign-in that works with any gateway that accepts a token, without a plugin per gateway.
- No pasted keys: IT delivers the config (managed config or `/.well-known/opencode`), the person signs in in the browser.
- One sign-in covers model providers and MCP servers.
- Tokens renew on their own; a person signs in again only when the identity provider requires it.
- Works when the browser and the opencode server are on different machines (SSH, containers, remote servers).

## Non-Goals

- Gateway features beyond auth. Team names and other extras stay in gateway plugins, such as the LiteLLM provider. Model discovery is covered by [Gateway model discovery](./gateway-model-discovery.md).
- Running an identity provider or registering clients in it. IT does that once.
- Gateway-side claim mapping. If a gateway needs custom claims (Portkey needs organisation and workspace claims, for example), IT adds them in the identity provider.
- Replacing provider-specific sign-ins such as ChatGPT or "Sign in with LiteLLM". Those keep working; an identity is for the company's own login.

## Config

### Identities

A new top-level `identities` map. Each entry has a `type`.

`oidc`: OpenID Connect sign-in with authorization code + PKCE.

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
}
```

- `issuer` is used to discover the provider's endpoints (`/.well-known/openid-configuration`).
- `client_id` is a public client registered by IT. `client_secret` is accepted for identity providers that require one, as with MCP's `oauth` block, but is not recommended.
- `scope` is the default scope, `openid` when unset. `offline_access` (or the provider's equivalent) lets opencode renew tokens without a new sign-in.
- `token` picks what is sent: `"access"` (default) or `"id"`. Most gateways validate access tokens; some setups validate ID tokens.
- `callback_port` and `redirect_uri` mean the same as in MCP's `oauth` block, except that `redirect_uri` must be an `http://` URL on `127.0.0.1` or `localhost` with the listener's port.
- Without a token lifetime from the identity provider, a JWT access token's `exp` applies; an opaque token is renewed hourly when there is a refresh token, and otherwise sent until the gateway refuses it. After a refresh that returns no ID token, the previous one is reused only while it hasn't expired.

`command`: run a program that prints a token. For companies that already have a token tool (an internal CLI, `az account get-access-token`, Vault).

```jsonc
{
  "identities": {
    "acme": {
      "type": "command",
      "name": "Acme SSO",
      "command": ["acme-auth", "token", "--audience", "ai-gateway"],
    },
  },
}
```

- The command prints either a bare token or JSON with `token` and an optional `expires_at` (ISO 8601 or Unix seconds). Without an expiry, the token is cached for 5 minutes and the command runs again. A token within 30 seconds of its expiry is renewed, as with `oidc`.
- The command runs on the machine running the opencode server.

### Using an identity

Providers and remote MCP servers take an `identity`. The token is sent as `Authorization: Bearer <token>`.

```jsonc
{
  "providers": {
    "acme-ai": {
      "name": "Acme AI",
      "package": "@opencode/ai/providers/openai-compatible",
      "settings": { "baseURL": "https://ai.acme.com/v1" },
      "identity": "acme",
    },
  },
  "mcp": {
    "servers": {
      "jira": { "type": "remote", "url": "https://mcp.acme.com/jira", "identity": "acme" },
    },
  },
}
```

When a gateway expects the token somewhere else, `{identity:<id>}` can be used in `headers`, like `{env:...}` and `{file:...}`. The provider must also name that identity in `identity`, which is what offers its sign-in; the token is then sent only in that header, with no `Authorization` header.

```jsonc
{
  "providers": {
    "portkey": {
      "settings": { "baseURL": "https://api.portkey.ai/v1" },
      "identity": "acme",
      "headers": { "x-portkey-api-key": "{identity:acme}" },
    },
  },
}
```

- Unlike `{env:...}`, `{identity:...}` is resolved on every request, not when config loads, so renewed tokens are used.
- An `identity` on an MCP server replaces its own OAuth discovery. A server with neither keeps today's behavior.
- An MCP server that uses an identity is never shared between Locations (`pool`) and keeps no tool listing across restarts, since the same identity name can stand for another account elsewhere.
- A provider or MCP server that names an identity no config defines fails with "identity <id> isn't defined"; it never falls back to another credential.
- A provider with an `identity` signs in through the identity's integration and has no integration of its own; a key configured for it is ignored.

### One identity provider, several audiences

Some identity providers issue a token for one audience only. In Microsoft Entra ID, a token for the AI gateway can't be used for an MCP server registered as a separate app. A user of an identity can override the scope:

```jsonc
{
  "providers": {
    "acme-ai": { "identity": { "id": "acme", "scope": "api://ai-gateway/.default offline_access" } },
  },
  "mcp": {
    "servers": {
      "jira": {
        "type": "remote",
        "url": "https://mcp.acme.com/jira",
        "identity": { "id": "acme", "scope": "api://jira-mcp/.default offline_access" },
      },
    },
  },
}
```

The person still signs in once. opencode uses the refresh token from that sign-in to get a token for each scope, as Entra and most identity providers allow.

## Sign-in

- An identity shows in `/connect` under each provider that uses it, not as an entry of its own. The provider keeps its own name ("Acme AI", or "LiteLLM" for `litellm`) and offers only "Sign in with Acme SSO": the identity's token is what it sends, so its own methods (an API key, its own sign-in) aren't offered. Connections made earlier with them stay listed. A provider with no integration of its own (a custom provider such as `acme-ai`) gets an entry with just that method.
- A remote MCP server that uses an identity offers the same "Sign in with Acme SSO" in the MCP dialog, in place of its own OAuth.
- Signing in through any of them stores one credential, for the identity. Every provider and MCP server that uses the identity then shows as connected with that sign-in, labelled with the person and the identity ("alice@acme.com · Acme SSO"), and their sign-out confirmation says that signing out applies to all of them.
- An identity has one sign-in. Once it is signed in, its providers offer no "Add account" and no rename for it: another account would only sign in again, and the label belongs to everything that uses the identity. Signing in again (when the sign-in needs renewing) replaces it.
- An `oidc` identity's sign-in reuses the MCP OAuth code (`packages/core/src/mcp/oauth.ts`, `packages/core/src/oauth/`): discovery, PKCE, the loopback callback, the pasted redirect URL fallback, refresh and credential storage.
- When the server is remote and the identity provider supports the device authorization grant, the method uses it instead: the person opens a URL and enters a short code, with nothing to paste back.
- A `command` identity needs no sign-in and offers none.
- Credentials live in the global credential store under `identity:<id>`, apart from provider and MCP integrations, so every Location shares one sign-in and an identity named like a provider (`openai`) never touches that provider's credentials. Where the sign-in is offered doesn't change where the credential lives, so a standalone entry for an identity (for example, once several providers use it) can be added later without moving credentials.
- A credential is bound to the issuer and `client_id` it was issued for. One that doesn't match the identity's current definition is never sent and its refresh token never used; the identity counts as signed out.
- A provider or MCP server whose identity has no valid token reports "sign in to Acme SSO" and points to `/connect`, instead of failing with a 401.
- Signing out of an identity, from any provider or MCP server that uses it, signs out every one of them.
- A refresh token the identity provider refuses invalidates that credential version in place. It stays, shown as needing a new sign-in, until the person signs in again, which replaces it.

## Delivery

- IT ships the identity and the providers that use it in managed config (MDM) or `/.well-known/opencode`. The person runs `/connect`, picks "Acme AI", chooses "Sign in with Acme SSO" and signs in.
- Policy uses the existing actions. For example, IT can allow `integration.connect` and `provider.use` only for `acme-ai`, so personal API keys can't be used.

## Gateway Plugins

Gateway plugins add what a gateway offers beyond auth, using the identity's token:

- LiteLLM: model discovery from `/v1/model/info`, team names.
- Kong: model discovery from the route's `/models`, for a gateway set up to list them.
- Portkey and Bifrost: model discovery from `/v1/models`.

A plugin reads the token through the provider's identity, so it works the same whether the person signed in with OIDC, a command or a key.

## Rollout

- Built behind the `identities` flag, then shipped without it together with the LiteLLM provider, after an end-to-end check with Okta and LiteLLM Enterprise's JWT auth.
- Kong shipped without a flag, after the same check with Okta and Kong Konnect's AI Gateway.
- Portkey and Bifrost can use identities, but stay behind their own `portkey` and `bifrost` flags.

## Implementation Status

Implemented:

- The `identities` config with `oidc` and `command` entries, `identity` on providers and remote MCP servers, and `{identity:<id>}` in provider and model `headers`.
- "Sign in with <identity>" under each provider and remote MCP server that uses an `oidc` identity: discovery from `issuer`, PKCE, the loopback callback and the pasted redirect URL, refresh, and one credential in the global store under `identity:<id>`, bound to the issuer and client.
- Providers and remote MCP servers sending the token as `Authorization: Bearer <token>`, read again on every request, and "Sign in to <name> in /connect." when there is no token. AI SDK packages get the token as bearer auth at their transport, not where they put an API key.

Not yet:

- The per-consumer `{ id, scope }` form of `identity`.
- Showing `command` identities in `/connect`.
- The device authorization grant.
- `{identity:<id>}` in MCP server `headers`.
- Retrying a provider request once with a renewed token after a 401.
- Token exchange and trust rules for identities from `/.well-known/opencode` (see below).
- Tracking where an identity's config came from, so a repository or `.well-known` config can't point it at another destination or add a token command. This is the same trust question as API keys and local MCP commands, and is handled separately.

## Open Questions

- Name: `identities`, `auth` or `sso`?
- Is `identity` plus `{identity:...}` the right pair, or only one of them?
- Should an identity also accept a pasted key (`type: "key"`), for gateways that issue per-person keys, so providers can switch between key and SSO without config changes?
- Token exchange (RFC 8693) for gateways that want a token issued for them rather than the person's sign-in token.
- `/.well-known/opencode` can now point people at a sign-in page. Should identities from `.well-known` require the issuer to be on the same domain, or a confirmation before first use?

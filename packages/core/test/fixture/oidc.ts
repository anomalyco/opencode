// An OpenID Connect provider for identity tests: discovery, an authorization endpoint that approves at once, and a
// token endpoint whose answers the test controls.

export const jwt = (claims: Record<string, unknown>) =>
  ["{}", JSON.stringify(claims), "sig"].map((part) => Buffer.from(part).toString("base64url")).join(".")
export const seconds = (offset: number) => Math.floor(Date.now() / 1000) + offset

/** The fake identity provider; `state` shapes its answers and records the token requests it got. */
export const identityProvider = () => {
  const state = {
    tokens: [] as URLSearchParams[],
    refresh: "issue" as "issue" | "reject",
    /** The token response's expires_in; undefined leaves it out. */
    expiresIn: 3600 as number | undefined,
    /** When the ID token expires, in seconds from now. */
    idExpiresIn: 3600,
    /** Whether a refresh returns a new ID token. */
    idOnRefresh: true,
    /** Issues a JWT access token that expires after this many seconds instead of an opaque one. */
    accessJwt: undefined as number | undefined,
    refreshToken: true,
    issued: 0,
  }
  const server = Bun.serve({
    port: 0,
    async fetch(request) {
      const url = new URL(request.url)
      const origin = url.origin
      if (url.pathname === "/.well-known/openid-configuration")
        return Response.json({
          issuer: origin,
          authorization_endpoint: `${origin}/authorize`,
          token_endpoint: `${origin}/token`,
          jwks_uri: `${origin}/jwks`,
          response_types_supported: ["code"],
          subject_types_supported: ["public"],
          id_token_signing_alg_values_supported: ["RS256"],
          code_challenge_methods_supported: ["S256"],
        })
      if (url.pathname === "/authorize") {
        const redirect = new URL(url.searchParams.get("redirect_uri") ?? "")
        redirect.searchParams.set("code", "code-1")
        redirect.searchParams.set("state", url.searchParams.get("state") ?? "")
        return Response.redirect(redirect.toString(), 302)
      }
      if (url.pathname === "/token" && request.method === "POST") {
        const body = new URLSearchParams(await request.text())
        state.tokens.push(body)
        const refreshing = body.get("grant_type") === "refresh_token"
        if (refreshing && state.refresh === "reject")
          return Response.json({ error: "invalid_grant", error_description: "Session not active" }, { status: 400 })
        state.issued++
        return Response.json({
          access_token:
            state.accessJwt === undefined
              ? `access-${state.issued}`
              : jwt({ n: state.issued, exp: seconds(state.accessJwt) }),
          ...(refreshing && !state.idOnRefresh
            ? {}
            : {
                id_token: jwt({
                  sub: "user",
                  email: "alice@acme.test",
                  n: state.issued,
                  exp: seconds(state.idExpiresIn),
                }),
              }),
          ...(state.refreshToken ? { refresh_token: `refresh-${state.issued}` } : {}),
          token_type: "Bearer",
          ...(state.expiresIn === undefined ? {} : { expires_in: state.expiresIn }),
        })
      }
      return new Response(null, { status: 404 })
    },
  })
  return { server, state, issuer: server.url.origin }
}

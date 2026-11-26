/**
 * DPoP (RFC 9449) proofs for OAuth token endpoints that bind refresh tokens to a device key. WebCrypto signs ES256 in
 * the raw R || S form JOSE requires, in Bun and Node alike.
 */

const algorithm = { name: "ECDSA", namedCurve: "P-256" } as const

/** Makes a new P-256 device key, as a private JWK to store with the credential it signs for. */
export const key = async () => {
  const pair = await crypto.subtle.generateKey(algorithm, true, ["sign", "verify"])
  return crypto.subtle.exportKey("jwk", pair.privateKey)
}

/** A private device key, as `key` returns it. */
export type Key = Awaited<ReturnType<typeof key>>

/**
 * Signs a proof for a POST to `url`. `jti` must be unique per request (some servers derive it from the authorization
 * code); `iat` is in Unix seconds, and `nonce` is the server's latest `DPoP-Nonce`.
 */
export const proof = async (input: { key: Key; url: string; jti: string; iat: number; nonce?: string }) => {
  // Only the public members go in the header; servers reject the extra fields WebCrypto exports (d, ext, key_ops).
  const jwk = { kty: input.key.kty, crv: input.key.crv, x: input.key.x, y: input.key.y }
  const claims = {
    jti: input.jti,
    htm: "POST",
    htu: input.url,
    iat: input.iat,
    ...(input.nonce ? { nonce: input.nonce } : {}),
  }
  const signing = `${encode({ typ: "dpop+jwt", alg: "ES256", jwk })}.${encode(claims)}`
  const signer = await crypto.subtle.importKey("jwk", input.key, algorithm, false, ["sign"])
  const signature = await crypto.subtle.sign(
    { name: "ECDSA", hash: "SHA-256" },
    signer,
    new TextEncoder().encode(signing),
  )
  return `${signing}.${Buffer.from(signature).toString("base64url")}`
}

function encode(value: unknown) {
  return Buffer.from(JSON.stringify(value)).toString("base64url")
}

export * as OauthDPoP from "./dpop.js"

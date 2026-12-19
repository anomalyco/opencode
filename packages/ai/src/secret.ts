const REDACTED = "<redacted>"

/** An API key: a plain string, or a `Secret` that never prints itself. */
export type ApiKeyInput = string | Secret

/**
 * A credential that never prints itself: `String`, `JSON.stringify` and `console.log` all give `"<redacted>"`.
 * `Secret.value` is the only way to read it.
 */
export class Secret {
  readonly #value: string

  private constructor(value: string) {
    this.#value = value
  }

  static make(value: string) {
    return new Secret(value)
  }

  /** The key itself; a plain string is its own value. */
  static value(key: ApiKeyInput) {
    return typeof key === "string" ? key : key.#value
  }

  /** Whether the secret is the `"<redacted>"` placeholder a printed one leaves, not a credential. */
  static isPlaceholder(secret: Secret) {
    return secret.#value === REDACTED
  }

  toString() {
    return REDACTED
  }

  toJSON() {
    return REDACTED
  }

  [Symbol.for("nodejs.util.inspect.custom")]() {
    return REDACTED
  }
}

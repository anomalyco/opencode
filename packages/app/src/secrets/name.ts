const SECRET_NAME_PATTERN = /^[A-Z_][A-Z0-9_]*$/

export function normalizeSecretName(raw: string) {
  return raw.trim().toUpperCase()
}

export function isValidSecretName(name: string) {
  return name.length > 0 && name.length <= 128 && SECRET_NAME_PATTERN.test(name)
}

/**
 * Extracts only the first token from `/secret <NAME>` arguments and discards any trailing tokens,
 * so an accidentally typed secret value after the name is never echoed into the dialog.
 */
export function parseSecretCommandName(input: string) {
  const first = input.trim().split(/\s+/)[0] ?? ""

  return normalizeSecretName(first)
}
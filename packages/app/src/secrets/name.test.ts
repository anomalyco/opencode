import { expect, test } from "bun:test"
import { isValidSecretName, parseSecretCommandName } from "./name"

test("parseSecretCommandName extracts only the first token and discards trailing secret text", () => {
  expect(parseSecretCommandName("elevenlabs_api_key")).toBe("ELEVENLABS_API_KEY")
  expect(parseSecretCommandName("  ELEVENLABS_API_KEY sk_super_secret_value  ")).toBe("ELEVENLABS_API_KEY")
  expect(parseSecretCommandName("")).toBe("")
})

test("isValidSecretName validates POSIX-style uppercase identifiers", () => {
  expect(isValidSecretName("ELEVENLABS_API_KEY")).toBe(true)
  expect(isValidSecretName("_PRIVATE_1")).toBe(true)
  expect(isValidSecretName("1INVALID")).toBe(false)
  expect(isValidSecretName("lowercase")).toBe(false)
  expect(isValidSecretName("HAS SPACE")).toBe(false)
  expect(isValidSecretName("")).toBe(false)
})
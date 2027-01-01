import { expect, test } from "bun:test"
import { Env } from "../src/env"

test("session environment omits server credentials", () => {
  const previousPassword = process.env.OPENCODE_PASSWORD
  const previousLegacyPassword = process.env.OPENCODE_SERVER_PASSWORD
  const previousValue = process.env.OPENCODE_SESSION_ENV_TEST
  process.env.OPENCODE_PASSWORD = "password"
  process.env.OPENCODE_SERVER_PASSWORD = "legacy"
  process.env.OPENCODE_SESSION_ENV_TEST = "included"

  const environment = Env.session()

  if (previousPassword === undefined) delete process.env.OPENCODE_PASSWORD
  else process.env.OPENCODE_PASSWORD = previousPassword
  if (previousLegacyPassword === undefined) delete process.env.OPENCODE_SERVER_PASSWORD
  else process.env.OPENCODE_SERVER_PASSWORD = previousLegacyPassword
  if (previousValue === undefined) delete process.env.OPENCODE_SESSION_ENV_TEST
  else process.env.OPENCODE_SESSION_ENV_TEST = previousValue

  expect(environment.OPENCODE_PASSWORD).toBeUndefined()
  expect(environment.OPENCODE_SERVER_PASSWORD).toBeUndefined()
  expect(environment.OPENCODE_SESSION_ENV_TEST).toBe("included")
})

test("session environment omits standalone launcher asset variables", () => {
  const previousList = process.env.OPENCODE_LAUNCHER_ENV
  const previousBin = process.env.OPENCODE_PTY_BIN
  process.env.OPENCODE_LAUNCHER_ENV = "OPENCODE_PTY_BIN"
  process.env.OPENCODE_PTY_BIN = "/launcher/opencode-pty"
  try {
    const environment = Env.session()
    expect(environment.OPENCODE_LAUNCHER_ENV).toBeUndefined()
    expect(environment.OPENCODE_PTY_BIN).toBeUndefined()
  } finally {
    if (previousList === undefined) delete process.env.OPENCODE_LAUNCHER_ENV
    else process.env.OPENCODE_LAUNCHER_ENV = previousList
    if (previousBin === undefined) delete process.env.OPENCODE_PTY_BIN
    else process.env.OPENCODE_PTY_BIN = previousBin
  }
})

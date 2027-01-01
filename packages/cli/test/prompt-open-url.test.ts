import { expect, test } from "bun:test"
import { Effect, Exit } from "effect"
import { openUrl } from "../src/ui/prompt"

test("suppresses browser open failures and reports false so callers can prompt manually", async () => {
  const exit = await Effect.runPromiseExit(openUrl("not-a-browser-url"))
  expect(exit).toEqual(Exit.succeed(false))
})

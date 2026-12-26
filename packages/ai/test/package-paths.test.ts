import { expect, test } from "bun:test"
import { check } from "../script/providers.js"

test("package exports, the providers barrel, entry files and core's models.dev snapshot agree with the provider modules", async () => {
  expect(await check()).toEqual([])
})

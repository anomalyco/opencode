import { expect, test } from "bun:test"
import type { OpenCodeClient } from "@opencode/client"
import { Effect, Exit } from "effect"
import { PluginsNotLoadedError, waitForPlugins } from "../src/services/plugin-startup"

const client = (list: () => Promise<{ data: unknown[] }>) => ({ plugin: { list } }) as unknown as OpenCodeClient

test("waits until plugins are listed", async () => {
  let calls = 0
  const exit = await Effect.runPromiseExit(
    waitForPlugins(
      client(async () => ({ data: ++calls < 3 ? [] : [{}] })),
      "/project",
    ),
  )
  expect(Exit.isSuccess(exit)).toBe(true)
  expect(calls).toBe(3)
})

test("fails instead of returning silently when plugins never finish loading", async () => {
  const error = await Effect.runPromise(
    Effect.flip(
      waitForPlugins(
        client(async () => ({ data: [] })),
        "/project",
        "100 millis",
      ),
    ),
  )
  expect(error).toBeInstanceOf(PluginsNotLoadedError)
  expect(error.message).toBe("No plugins were active in /project after 100ms, so the result would be incomplete")
})

test("leaves a failed request to the read that follows", async () => {
  const exit = await Effect.runPromiseExit(
    waitForPlugins(
      client(() => Promise.reject(new Error("offline"))),
      "/project",
    ),
  )
  expect(Exit.isSuccess(exit)).toBe(true)
})

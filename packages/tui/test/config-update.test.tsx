/** @jsxImportSource @opentui/solid */
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { createEffect } from "solid-js"
import { ConfigProvider, resolve, useConfig, type Info, type Interface } from "../src/config"

test("applies only the newest of queued config saves", async () => {
  let stored: Info = { theme: { name: "opencode" } }
  const written: string[] = []
  const service: Interface = {
    get: async () => stored,
    update: async (update) => {
      await Bun.sleep(20)
      const next = structuredClone(stored)
      update(next)
      stored = next
      written.push(next.theme?.name ?? "")
      return next
    },
  }
  const seen: string[] = []
  let context: ReturnType<typeof useConfig> | undefined

  function Consumer() {
    context = useConfig()
    createEffect(() => seen.push(context!.data.theme?.name ?? ""))
    return <text>config</text>
  }

  const app = await testRender(
    () => (
      <ConfigProvider config={resolve(stored, { terminalSuspend: true })} service={service}>
        <Consumer />
      </ConfigProvider>
    ),
    { width: 40, height: 5 },
  )
  try {
    const saves = ["aura", "ayu", "nord"].map((name) =>
      context!.update((draft) => {
        draft.theme = { ...draft.theme, name }
      }),
    )
    await Promise.all(saves)
    expect(written).toEqual(["aura", "ayu", "nord"])
    expect(seen).toEqual(["opencode", "nord"])
  } finally {
    app.renderer.destroy()
  }
})

test("applies the last successful queued save when the newest save fails", async () => {
  let stored: Info = { theme: { name: "opencode" } }
  const service: Interface = {
    get: async () => stored,
    update: async (update) => {
      await Bun.sleep(20)
      const next = structuredClone(stored)
      update(next)
      if (next.theme?.name === "broken") throw new Error("Invalid CLI config update")
      stored = next
      return next
    },
  }
  let context: ReturnType<typeof useConfig> | undefined

  function Consumer() {
    context = useConfig()
    return <text>config</text>
  }

  const app = await testRender(
    () => (
      <ConfigProvider config={resolve(stored, { terminalSuspend: true })} service={service}>
        <Consumer />
      </ConfigProvider>
    ),
    { width: 40, height: 5 },
  )
  try {
    const saves = ["aura", "broken"].map((name) =>
      context!.update((draft) => {
        draft.theme = { ...draft.theme, name }
      }),
    )
    const results = await Promise.allSettled(saves)
    expect(results.map((result) => result.status)).toEqual(["fulfilled", "rejected"])
    expect(stored.theme?.name).toBe("aura")
    expect(context!.data.theme?.name).toBe("aura")
  } finally {
    app.renderer.destroy()
  }
})

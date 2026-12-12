import { describe, expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createData } from "@opencode/client/solid"
import { OpenCode } from "@opencode/client/promise"
import { createServerFlag, createServerFlagsReady } from "./flag"

const until = async (check: () => boolean) => {
  while (!check()) await new Promise<void>((resolve) => setImmediate(resolve))
}

const server = (flags: Record<string, boolean>) =>
  OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: Object.assign(
      async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = new URL(new Request(input, init).url)

        return Response.json({
          location: { directory: url.searchParams.get("location[directory]") ?? "/project" },
          data: flags,
        })
      },
      { preconnect: () => {} },
    ),
  })

describe("createServerFlagsReady", () => {
  test("is false until the server answers, then true", async () => {
    const api = server({})

    await createRoot(async (dispose) => {
      const data = createData({
        api: () => api,
        directory: "/project",
        event: { on: () => () => {}, listen: () => () => {} },
      })

      try {
        const flag = createServerFlag(() => data, "desktop_go_onboarding_kill")
        const ready = createServerFlagsReady(() => data)
        expect(ready()).toBe(false)
        await until(ready)
        expect(ready()).toBe(true)
        expect(flag()).toBe(false)
      } finally {
        dispose()
      }
    })
  })

  test("stays false after a sync that fails", async () => {
    let requested = false

    const api = OpenCode.make({
      baseUrl: "http://opencode.local",
      fetch: Object.assign(
        async () => {
          requested = true
          throw new Error("offline")
        },
        { preconnect: () => {} },
      ),
    })

    await createRoot(async (dispose) => {
      const data = createData({
        api: () => api,
        directory: "/project",
        event: { on: () => () => {}, listen: () => () => {} },
      })

      try {
        createServerFlag(() => data, "desktop_go_onboarding_kill")
        const ready = createServerFlagsReady(() => data)
        await until(() => requested)
        await new Promise<void>((resolve) => setImmediate(resolve))
        expect(ready()).toBe(false)
      } finally {
        dispose()
      }
    })
  })
})

describe("createServerFlag", () => {
  test.each([true, false])("reads desktop_go_onboarding_kill as %s from the server", async (enabled) => {
    const api = server({ desktop_go_onboarding_kill: enabled })

    await createRoot(async (dispose) => {
      const data = createData({
        api: () => api,
        directory: "/project",
        event: { on: () => () => {}, listen: () => () => {} },
      })

      try {
        const flag = createServerFlag(() => data, "desktop_go_onboarding_kill")
        expect(flag()).toBe(false)
        await until(() => data.location.flags.list() !== undefined)
        expect(flag()).toBe(enabled)
      } finally {
        dispose()
      }
    })
  })

  test("reads a flag at the location it is given", async () => {
    const directories: string[] = []

    const api = OpenCode.make({
      baseUrl: "http://opencode.local",
      fetch: Object.assign(
        async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = new URL(new Request(input, init).url)
          const directory = url.searchParams.get("location[directory]") ?? "/project"
          directories.push(directory)

          return Response.json({ location: { directory }, data: { desktop_go_onboarding_kill: true } })
        },
        { preconnect: () => {} },
      ),
    })

    await createRoot(async (dispose) => {
      const data = createData({
        api: () => api,
        directory: "/project",
        event: { on: () => () => {}, listen: () => () => {} },
      })

      try {
        const flag = createServerFlag(() => data, "desktop_go_onboarding_kill", () => "/worktree")
        await until(() => flag())
        expect(directories).toContain("/worktree")
      } finally {
        dispose()
      }
    })
  })
})

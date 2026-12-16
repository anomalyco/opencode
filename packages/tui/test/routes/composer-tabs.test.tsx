/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import { testRender } from "@opentui/solid"
import { createSignal } from "solid-js"
import type { Plugin } from "@opencode/plugin/tui"
import { busyCounts, busyTab, createComposerTabs } from "../../src/routes/session/composer/tabs"

async function setup(defaultTab?: string) {
  const [open, setOpen] = createSignal(false)
  let tabs!: ReturnType<typeof createComposerTabs>
  const app = await testRender(
    () => {
      tabs = createComposerTabs({ open, defaultTab: () => defaultTab })
      return <text>{tabs.active()}</text>
    },
    { width: 20, height: 1 },
  )
  return { app, tabs, setOpen }
}

test("composer tabs keep a canonical order and the active tab while Scripts comes and goes", async () => {
  const { app, tabs, setOpen } = await setup()
  try {
    tabs.register({ id: "terminals", label: "Terminals" })
    tabs.register({ id: "subagents", label: "Subagents" })
    tabs.register({ id: "shell", label: "Shell" })
    setOpen(true)
    expect(tabs.active()).toBe("subagents")
    tabs.setActive("shell")

    const remove = tabs.register({ id: "jobs", label: "Scripts" })
    expect(tabs.list().map((tab) => tab.id)).toEqual(["subagents", "shell", "jobs", "terminals"])
    expect(tabs.active()).toBe("shell")
    remove()
    expect(tabs.active()).toBe("shell")

    const again = tabs.register({ id: "jobs", label: "Scripts" })
    tabs.setActive("jobs")
    again()
    expect(tabs.active()).toBe("subagents")
  } finally {
    app.renderer.destroy()
  }
})

test("composer tabs open on the requested tab", async () => {
  const { app, tabs, setOpen } = await setup("jobs")
  try {
    tabs.register({ id: "subagents", label: "Subagents" })
    tabs.register({ id: "jobs", label: "Scripts" })
    setOpen(true)
    expect(tabs.active()).toBe("jobs")
  } finally {
    app.renderer.destroy()
  }
})

test("composer tabs switch to the requested tab once it registers, until the user picks one", async () => {
  const { app, tabs, setOpen } = await setup("shell")
  try {
    tabs.register({ id: "subagents", label: "Subagents" })
    setOpen(true)
    expect(tabs.active()).toBe("subagents")
    tabs.register({ id: "shell", label: "Shell" })
    expect(tabs.active()).toBe("shell")
    tabs.register({ id: "jobs", label: "Scripts" })
    expect(tabs.active()).toBe("shell")
    tabs.setActive("subagents")
    tabs.register({ id: "terminals", label: "Terminals" })
    expect(tabs.active()).toBe("subagents")
  } finally {
    app.renderer.destroy()
  }
})

test("the picker opens on the first busy tab, else Subagents", () => {
  const counts = (jobs: unknown[], shells: unknown[], media = true) =>
    busyCounts({
      data: {
        job: { list: () => jobs },
        session: { family: () => ["ses_root", "ses_child"], status: () => "idle", get: () => undefined },
        shell: { list: () => shells },
      } as unknown as Plugin.Context["data"],
      sessionID: "ses_root",
      location: { directory: "/project" },
      media,
    })

  const script = counts([{ id: "job_1", kind: "codemode", sessionID: "ses_root" }], [])
  expect(script).toEqual({ scripts: 1, images: 0, videos: 0, subagents: 0, shells: 0 })
  expect(busyTab(script)).toBe("jobs")

  const shell = counts([], [{ metadata: { sessionID: "ses_root" } }, { metadata: { sessionID: "ses_other" } }])
  expect(shell).toEqual({ scripts: 0, images: 0, videos: 0, subagents: 0, shells: 1 })
  expect(busyTab(shell)).toBe("shell")

  expect(busyTab(counts([], []))).toBe("subagents")
})

test("the session's own image and video jobs count and open the jobs tab, behind media_jobs", () => {
  const jobs = [
    { id: "image_1", kind: "image", sessionID: "ses_root" },
    { id: "video_1", kind: "video", sessionID: "ses_root" },
    { id: "video_2", kind: "video", sessionID: "ses_root" },
    { id: "video_child", kind: "video", sessionID: "ses_child" },
  ]
  const counts = (media: boolean) =>
    busyCounts({
      data: {
        job: { list: () => jobs },
        session: { family: () => ["ses_root"], status: () => "idle", get: () => undefined },
        shell: { list: () => [{ metadata: { sessionID: "ses_root" } }] },
      } as unknown as Plugin.Context["data"],
      sessionID: "ses_root",
      location: { directory: "/project" },
      media,
    })

  expect(counts(true)).toEqual({ scripts: 0, images: 1, videos: 2, subagents: 0, shells: 1 })
  expect(busyTab(counts(true))).toBe("jobs")
  expect(counts(false)).toEqual({ scripts: 0, images: 0, videos: 0, subagents: 0, shells: 1 })
  expect(busyTab(counts(false))).toBe("shell")
})

test("the picker opens on running subagents whatever else runs", () => {
  for (const scripts of [0, 1, 2])
    for (const shells of [0, 1, 2])
      expect(busyTab({ scripts, images: 1, videos: 1, subagents: 1, shells })).toBe("subagents")
})

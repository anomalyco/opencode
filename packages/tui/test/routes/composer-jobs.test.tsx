/** @jsxImportSource @opentui/solid */
import { testRender } from "@opentui/solid"
import type { JobInfo } from "@opencode/client"
import { afterAll, expect, test } from "bun:test"
import { onMount } from "solid-js"
import { ConfigProvider } from "../../src/config"
import { ClientProvider } from "../../src/context/client"
import { DataProvider, useData } from "../../src/context/data"
import { Keymap } from "../../src/context/keymap"
import { LocationProvider } from "../../src/context/location"
import { RouteProvider } from "../../src/context/route"
import { StorageProvider } from "../../src/context/storage"
import { ThemeProvider } from "../../src/context/theme"
import { Composer } from "../../src/routes/session/composer"
import { DialogProvider } from "../../src/ui/dialog"
import { ToastProvider } from "../../src/ui/toast"
import { tmpdir } from "../fixture/fixture"
import { createApi, createEventStream, createFetch, directory, json } from "../fixture/tui-client"
import { TestTuiContexts } from "../fixture/tui-environment"
import { createTuiResolvedConfig } from "../fixture/tui-runtime"
import { until } from "../fixture/turn"

const state = await tmpdir()
afterAll(() => state[Symbol.asyncDispose]())

// Two hours ago, so a row's run time reads the same for the whole test.
const started = Date.now() - 2 * 60 * 60 * 1000
const base = { sessionID: "parent", status: "running", time: { started } } as const
const script: JobInfo = { ...base, kind: "codemode", id: "cm_1", title: "Reindex" }
const video: JobInfo = {
  ...base,
  kind: "video",
  id: "video_1",
  path: "/work/out/clip.mp4",
  progress: { progress: 0.42 },
}
const image: JobInfo = { ...base, kind: "image", id: "image_1", path: "/work/out/hero", model: "opencode/painter" }

async function renderComposer(jobs: JobInfo[], mediaJobs: boolean) {
  const events = createEventStream()
  const cancelled: string[] = []
  const ready = Promise.withResolvers<void>()
  const calls = createFetch((url, request) => {
    if (url.pathname === "/api/session/active") return json({ data: {} })
    if (url.pathname === "/api/session/parent")
      return json({
        data: {
          id: "parent",
          projectID: "proj_test",
          title: "Parent",
          agent: "build",
          location: { directory },
          cost: 0,
          tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
          time: { created: 0, updated: 0 },
        },
      })
    if (url.pathname === "/api/experimental/job") return json({ data: jobs })
    const cancelID = url.pathname.match(/^\/api\/experimental\/job\/([^/]+)\/cancel$/)?.[1]
    if (cancelID && request.method === "POST") {
      cancelled.push(cancelID)
      return new Response(null, { status: 204 })
    }
  }, events)

  function Content() {
    const data = useData()
    onMount(() => {
      void Promise.all([data.session.sync("parent"), data.job.sync("parent")])
        .then(() => until(() => data.job.list("parent").length === jobs.length))
        .then(() => ready.resolve(), ready.reject)
    })
    return <Composer sessionID="parent" open={true} defaultTab="jobs" />
  }

  const app = await testRender(
    () => (
      <TestTuiContexts directory={directory} paths={{ state: state.path }}>
        <StorageProvider>
          <ConfigProvider config={createTuiResolvedConfig({ experimental: { media_jobs: mediaJobs } })}>
            <Keymap.Provider>
              <ClientProvider api={createApi(calls.fetch)}>
                <DataProvider directory={process.cwd()}>
                  <LocationProvider>
                    <RouteProvider initialRoute={{ type: "session", sessionID: "parent" }}>
                      <ThemeProvider mode="dark" source={{ discover: async () => ({}) }}>
                        <ToastProvider>
                          <DialogProvider>
                            <Content />
                          </DialogProvider>
                        </ToastProvider>
                      </ThemeProvider>
                    </RouteProvider>
                  </LocationProvider>
                </DataProvider>
              </ClientProvider>
            </Keymap.Provider>
          </ConfigProvider>
        </StorageProvider>
      </TestTuiContexts>
    ),
    { width: 100, height: 20, kittyKeyboard: true },
  )
  await ready.promise
  await app.renderOnce()
  const settle = (info: JobInfo, status: JobInfo["status"]) =>
    events.emit({
      id: `evt_${info.id}_${status}`,
      created: Date.now(),
      type: "experimental.job.updated",
      data: { info: { ...info, status } },
    })
  // The event reaches the store on a later turn, so render until the row is gone.
  const gone = (text: string) =>
    until(async () => {
      await app.renderOnce()
      return !app.captureCharFrame().includes(text)
    })
  return { app, cancelled, settle, gone }
}

test("the jobs tab lists running image and video jobs with their file, model, progress and run time", async () => {
  const composer = await renderComposer([script, video, image], true)
  try {
    const frame = composer.app.captureCharFrame()
    expect(frame).toContain("Jobs")
    expect(frame).not.toContain("Scripts")
    expect(frame).toMatch(/Script Reindex +2h 0m/)
    expect(frame).toMatch(/Video  clip\.mp4 +42% 2h 0m/)
    expect(frame).toMatch(/Image  hero opencode\/painter +2h 0m/)
    expect(frame).toContain("cancel ctrl+d")
  } finally {
    composer.app.renderer.destroy()
  }
})

test("a media job is cancelled like a script and leaves the list when it settles", async () => {
  const composer = await renderComposer([script, video, image], true)
  try {
    composer.app.mockInput.pressArrow("down")
    composer.app.mockInput.pressKey("d", { ctrl: true })
    await until(() => composer.cancelled.length > 0)
    expect(composer.cancelled).toEqual(["video_1"])

    composer.settle(video, "cancelled")
    await composer.gone("clip.mp4")
    expect(composer.app.captureCharFrame()).toContain("hero")

    // With only scripts left the tab is the Scripts tab again, and its rows drop the kind.
    composer.settle(image, "completed")
    await composer.gone("hero")
    const frame = composer.app.captureCharFrame()
    expect(frame).toContain("Scripts")
    expect(frame).not.toContain("Jobs")
    expect(frame).toMatch(/ Reindex +2h 0m/)
    expect(frame).not.toContain("Script Reindex")
  } finally {
    composer.app.renderer.destroy()
  }
})

test("without media_jobs the tab lists scripts alone", async () => {
  const composer = await renderComposer([script, video, image], false)
  try {
    const frame = composer.app.captureCharFrame()
    expect(frame).toContain("Scripts")
    expect(frame).toContain("Reindex")
    expect(frame).not.toContain("Jobs")
    expect(frame).not.toContain("clip.mp4")
    expect(frame).not.toContain("hero")
  } finally {
    composer.app.renderer.destroy()
  }
})

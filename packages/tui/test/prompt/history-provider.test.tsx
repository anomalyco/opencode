/** @jsxImportSource @opentui/solid */
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import FastCheck from "fast-check"
import { mkdir, readdir, utimes } from "node:fs/promises"
import path from "node:path"
import { pathToFileURL } from "node:url"
import { createEffect } from "solid-js"
import { ClientProvider } from "../../src/context/client"
import { TuiPathsProvider } from "../../src/context/runtime"
import { persistablePrompt, PromptHistoryProvider, usePromptHistory } from "../../src/prompt/history"
import { PromptStashProvider, usePromptStash } from "../../src/prompt/stash"
import { tmpdir } from "../fixture/fixture"
import { createApi, createFetch } from "../fixture/tui-client"
import { TestTuiContexts } from "../fixture/tui-environment"

async function renderStash(state: string) {
  const ready = Promise.withResolvers<ReturnType<typeof usePromptStash>>()
  const visible = Promise.withResolvers<void>()
  function Consumer() {
    const stash = usePromptStash()
    ready.resolve(stash)
    createEffect(() => {
      if (stash.list().length) visible.resolve()
    })
    return <box />
  }
  const app = await testRender(
    () => (
      <TuiPathsProvider value={{ cwd: state, home: state, state, worktree: state }}>
        <PromptStashProvider>
          <Consumer />
        </PromptStashProvider>
      </TuiPathsProvider>
    ),
    { width: 80, height: 24 },
  )
  const stash = await ready.promise
  await stash.loaded
  return { ...stash, visible: visible.promise, [Symbol.asyncDispose]: async () => app.renderer.destroy() }
}

test("popping in one terminal keeps the other terminal's stashed prompt", async () => {
  await using tmp = await tmpdir()
  await using a = await renderStash(tmp.path)
  await using b = await renderStash(tmp.path)
  await a.push({ prompt: { ...entry(), text: "alpha" } })
  await b.visible
  expect(b.list()[0]?.prompt.text).toBe("alpha")
  await b.push({ prompt: { ...entry(), text: "beta" } })
  expect((await b.pop())?.prompt.text).toBe("beta")
  expect(b.list().map((item) => item.prompt.text)).toEqual(["alpha"])
  await using reopened = await renderStash(tmp.path)
  expect(reopened.list().map((item) => item.prompt.text)).toEqual(["alpha"])
})

test("concurrent stash edits cannot remove another terminal's selection", async () => {
  await using tmp = await tmpdir()
  await using a = await renderStash(tmp.path)
  await using b = await renderStash(tmp.path)
  await Promise.all([a.push({ prompt: { ...entry(), text: "one" } }), b.push({ prompt: { ...entry(), text: "two" } })])

  await using other = await renderStash(tmp.path)
  const [first, second] = other.list()
  expect(
    other
      .list()
      .map((item) => item.prompt.text)
      .sort(),
  ).toEqual(["one", "two"])
  if (!first) throw new Error("Expected a stashed prompt")
  expect(await a.remove(first)).toEqual(first)
  expect(await b.remove(first)).toBeUndefined()
  expect(await b.pop()).toEqual(second)
})

test("a full history keeps prompts another terminal saved after this one loaded", async () => {
  await using tmp = await tmpdir()
  const seeded = Array.from({ length: 50 }, (_, index) => JSON.stringify({ ...entry(), text: `old-${index}` }) + "\n")
  const a = await renderHistory(tmp.path, seeded.join(""))
  const b = await renderHistory(tmp.path)
  try {
    await Promise.all([a.history.loaded, b.history.loaded])
    await a.history.append(undefined, undefined, { ...entry(), text: "a-one" })
    await a.history.append(undefined, undefined, { ...entry(), text: "a-two" })
    await b.history.append(undefined, undefined, { ...entry(), text: "b-one" })

    const text = await Bun.file(path.join(tmp.path, "state", "prompt-history.jsonl")).text()
    const saved = text
      .trimEnd()
      .split("\n")
      .map((line) => JSON.parse(line).text)
    expect(saved).toHaveLength(50)
    expect(saved.slice(-4)).toEqual(["old-49", "a-one", "a-two", "b-one"])
  } finally {
    a.app.renderer.destroy()
    b.app.renderer.destroy()
  }
})

test("down rejects at the newest history item with an empty prompt", async () => {
  await using tmp = await tmpdir()
  const setup = await renderHistory(tmp.path)
  try {
    setup.history.append(undefined, undefined, { text: "previous", files: [], agents: [], pasted: [] })

    expect(setup.history.move(1, "")).toBeUndefined()
    expect(setup.history.move(-1, "")?.text).toBe("previous")
    expect(setup.history.move(1, "previous")?.text).toBe("")
  } finally {
    setup.app.renderer.destroy()
  }
})

test("shares prompt history across sessions and the home composer", async () => {
  await using tmp = await tmpdir()
  const setup = await renderHistory(tmp.path)
  try {
    setup.history.append(undefined, undefined, { text: "a-one", files: [], agents: [], pasted: [] })
    setup.history.append(undefined, undefined, { text: "b-one", files: [], agents: [], pasted: [] })
    setup.history.append(undefined, undefined, { text: "a-two", files: [], agents: [], pasted: [] })

    expect(setup.history.move(-1, "")?.text).toBe("a-two")
    expect(setup.history.move(-1, "a-two")?.text).toBe("b-one")
    expect(setup.history.move(-1, "b-one")?.text).toBe("a-one")
  } finally {
    setup.app.renderer.destroy()
  }
})

test("keeps legacy unscoped history on the home composer", async () => {
  await using tmp = await tmpdir()
  const legacy = JSON.stringify({ text: "legacy", files: [], agents: [], pasted: [] }) + "\n"
  const setup = await renderHistory(tmp.path, legacy)
  try {
    expect((await waitForHistory(setup.history))?.text).toBe("legacy")

    expect(setup.history.move(1, "legacy")?.text).toBe("")
  } finally {
    setup.app.renderer.destroy()
  }
})

test("scoped recall filters by session or project directory while global recalls every entry", async () => {
  await using tmp = await tmpdir()
  const seeded = [
    { ...entry(), text: "a-one", sessionID: "ses_a", directory: "/proj/a" },
    { ...entry(), text: "a-one", sessionID: "ses_c", directory: "/proj/a" },
    { ...entry(), text: "b-one", sessionID: "ses_b", directory: "/proj/b" },
    { ...entry(), text: "a-two", sessionID: "ses_c", directory: "/proj/a" },
    { ...entry(), text: "legacy" },
  ]
    .map((line) => JSON.stringify(line))
    .join("\n")
  // Separate state directories: loading rewrites the file, so a second provider must not read it mid-write.
  const session = await renderHistory(path.join(tmp.path, "session"), seeded, () => ({
    scope: "session",
    sessionID: "ses_a",
    directory: "/proj/a",
  }))
  const directory = await renderHistory(path.join(tmp.path, "directory"), seeded, () => ({
    scope: "directory",
    sessionID: "ses_a",
    directory: "/proj/a",
  }))
  const global = await renderHistory(path.join(tmp.path, "global"), seeded, () => ({
    scope: "global",
    sessionID: "ses_a",
    directory: "/proj/a",
  }))
  try {
    await Promise.all([session.history.loaded, directory.history.loaded, global.history.loaded])
    expect(session.history.move(-1, "")?.text).toBe("a-one")
    expect(session.history.move(-1, "a-one")).toBeUndefined()
    expect(session.history.move(1, "a-one")?.text).toBe("")

    expect(directory.history.move(-1, "")?.text).toBe("a-two")
    expect(directory.history.move(-1, "a-two")?.text).toBe("a-one")
    expect(directory.history.move(-1, "a-one")).toBeUndefined()

    expect(global.history.move(-1, "")?.text).toBe("legacy")
    expect(global.history.move(-1, "legacy")?.text).toBe("a-two")
    expect(global.history.move(-1, "a-two")?.text).toBe("b-one")
    // The prompt sent from two different sessions is recalled once.
    expect(global.history.move(-1, "b-one")?.text).toBe("a-one")
    expect(global.history.move(-1, "a-one")).toBeUndefined()

    // Recalled entries keep no session or directory metadata.
    global.history.reset()
    const recalled = global.history.move(-1, "")
    expect(recalled).toEqual({ ...entry(), text: "legacy", skills: [] })
    expect("sessionID" in recalled!).toBe(false)
  } finally {
    session.app.renderer.destroy()
    directory.app.renderer.destroy()
    global.app.renderer.destroy()
  }
})

test("reset clears browsing position and live draft, and move returns a deep copy", async () => {
  await using tmp = await tmpdir()
  const setup = await renderHistory(tmp.path)
  try {
    setup.history.append(undefined, undefined, {
      text: "[Pasted ~3 lines] ",
      files: [],
      agents: [],
      pasted: [{ text: "a\nb\nc", source: { start: 0, end: 17, text: "[Pasted ~3 lines]" } }],
    })

    const recalled = setup.history.move(-1, "unsent draft")
    expect(recalled?.text).toBe("[Pasted ~3 lines] ")
    recalled!.pasted[0]!.source.start = 99
    recalled!.pasted.push({ text: "extra", source: { start: 0, end: 5, text: "extra" } })

    setup.history.reset()
    expect(setup.history.move(1, "")).toBeUndefined()

    const again = setup.history.move(-1, "fresh draft")
    expect(again?.pasted).toEqual([{ text: "a\nb\nc", source: { start: 0, end: 17, text: "[Pasted ~3 lines]" } }])
    expect(setup.history.move(1, "[Pasted ~3 lines] ")?.text).toBe("fresh draft")
  } finally {
    setup.app.renderer.destroy()
  }
})

async function renderHistory(root: string, persisted?: string, recall?: () => { scope: "global" | "session" | "directory"; sessionID?: string; directory?: string }) {
  const state = path.join(root, "state")
  await mkdir(state, { recursive: true })
  if (persisted) await Bun.write(path.join(state, "prompt-history.jsonl"), persisted)
  let history: ReturnType<typeof usePromptHistory>

  function Consumer() {
    history = recall ? usePromptHistory(recall) : usePromptHistory()
    return <box />
  }

  const app = await testRender(() => (
    <TuiPathsProvider value={{ cwd: root, home: root, state, worktree: root }}>
      <PromptHistoryProvider>
        <Consumer />
      </PromptHistoryProvider>
    </TuiPathsProvider>
  ))
  await app.renderOnce()
  return { app, history: history! }
}

async function waitForHistory(history: ReturnType<typeof usePromptHistory>) {
  for (const _ of Array.from({ length: 100 })) {
    const item = history.move(-1, "")
    if (item) return item
    await Bun.sleep(1)
  }
}

test("history and the stash save each entry for the client's server, and prune old videos when they load and drop one", async () => {
  await using tmp = await tmpdir()
  let run = 0
  // Nearly full files whose entries each name an old kept video or not; then prompts for the stash or history.
  const seeded = FastCheck.array(FastCheck.boolean(), { minLength: 45, maxLength: 50 })
  const added = FastCheck.array(FastCheck.tuple(FastCheck.boolean(), FastCheck.base64String({ maxLength: 8 })), {
    maxLength: 8,
  })
  await FastCheck.assert(
    FastCheck.asyncProperty(FastCheck.tuple(seeded, seeded, added), async ([historySeed, stashSeed, prompts]) => {
      const state = path.join(tmp.path, String(run++))
      const media = path.join(state, "prompt-media")
      const read = (list: string) => Bun.file(path.join(state, `prompt-${list}.jsonl`)).text()
      const day = new Date(Date.now() - 25 * 3_600_000)
      for (const [list, seed] of Object.entries({ history: historySeed, stash: stashSeed })) {
        const lines = seed.map(async (named, index) => {
          const file = path.join(media, `${list}-${index}.mp4`)
          await Bun.write(file, "").then(() => utimes(file, day, day))
          const prompt = entry(...(named ? [{ uri: pathToFileURL(file).href, path: file }] : []))
          return JSON.stringify(list === "history" ? prompt : { prompt, timestamp: 1 }) + "\n"
        })
        await Bun.write(path.join(state, `prompt-${list}.jsonl`), (await Promise.all(lines)).join(""))
      }
      const old = await readdir(media)
      // An old video is on disk exactly when an entry names it.
      const pruned = async () => {
        const [listed, text] = [await readdir(media), (await read("history")) + (await read("stash"))]
        expect(old.filter((name) => listed.includes(name) !== text.includes(name))).toEqual([])
      }
      let history: ReturnType<typeof usePromptHistory> | undefined
      let stash: ReturnType<typeof usePromptStash> | undefined
      function Consumer() {
        history = usePromptHistory()
        stash = usePromptStash()
        return <box />
      }
      const app = await testRender(() => (
        <TestTuiContexts paths={{ cwd: tmp.path, home: tmp.path, state, worktree: tmp.path }}>
          <ClientProvider api={createApi(createFetch().fetch)} url={`${SERVER}/base/`}>
            <PromptHistoryProvider>
              <PromptStashProvider>
                <Consumer />
              </PromptStashProvider>
            </PromptHistoryProvider>
          </ClientProvider>
        </TestTuiContexts>
      ))
      try {
        await Promise.all([history!.loaded, stash!.loaded])
        await pruned()
        for (const [toStash, data] of prompts) {
          const prompt = entry({ uri: `data:video/mp4;base64,${data}` }, { uri: "file:///srv/a" })
          await (toStash ? stash!.push({ prompt }) : history!.append(undefined, undefined, prompt))
          const last = JSON.parse((await read(toStash ? "stash" : "history")).trimEnd().split("\n").at(-1)!)
          expect(toStash ? last.prompt : last).toEqual(persistablePrompt(prompt, state, SERVER))
          await pruned()
        }
      } finally {
        app.renderer.destroy()
      }
    }),
    { numRuns: 20 },
  )
})

const SERVER = "https://devbox.example:4096"
const entry = (...files: { uri: string; path?: string }[]) => ({ text: "", files, agents: [], pasted: [] })

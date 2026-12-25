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
import {
  MAX_HISTORY_ENTRIES,
  persistablePrompt,
  PromptHistoryProvider,
  usePromptHistory,
} from "../../src/prompt/history"
import { PromptStashProvider, usePromptStash } from "../../src/prompt/stash"
import { tmpdir } from "../fixture/fixture"
import { createApi, createFetch } from "../fixture/tui-client"
import { TestTuiContexts } from "../fixture/tui-environment"

const prompt = (text: string) => ({ text, files: [], agents: [], pasted: [] })
const earlier = { ...prompt("earlier"), sessionID: "ses_c" }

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
    await Promise.all([a.home.loaded, b.home.loaded])
    await a.home.append(undefined, { ...entry(), text: "a-one" })
    await a.home.append(undefined, { ...entry(), text: "a-two" })
    await b.home.append(undefined, { ...entry(), text: "b-one" })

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

test("a save trims only its own session's prompts from the file terminals share", async () => {
  await using tmp = await tmpdir()
  const seeded = Array.from({ length: MAX_HISTORY_ENTRIES }, (_, index) => ({
    ...prompt(`a-${index}`),
    sessionID: "ses_a",
  }))
  const one = await renderHistory(tmp.path, seeded.map((line) => JSON.stringify(line) + "\n").join(""))
  const two = await renderHistory(tmp.path)
  try {
    await Promise.all([one.a.loaded, two.b.loaded])
    await two.b.append("ses_b", prompt("b-one"))
    await one.a.append("ses_a", prompt("a-new"))

    expect(await persisted(tmp.path, MAX_HISTORY_ENTRIES + 1)).toEqual([
      ...seeded.slice(1),
      { ...prompt("b-one"), sessionID: "ses_b" },
      { ...prompt("a-new"), sessionID: "ses_a" },
    ])
  } finally {
    one.app.renderer.destroy()
    two.app.renderer.destroy()
  }
})

test("down rejects at the newest history item with an empty prompt", async () => {
  await using tmp = await tmpdir()
  const setup = await renderHistory(tmp.path)
  try {
    setup.home.append(undefined, prompt("previous"))

    expect(setup.home.move(1, "")).toBeUndefined()
    expect(setup.a.move(1, "")).toBeUndefined()
    expect(setup.home.move(-1, "")?.text).toBe("previous")
    expect(setup.home.move(1, "previous")?.text).toBe("")
  } finally {
    setup.app.renderer.destroy()
  }
})

test("a session-scoped history recalls only the prompts sent to it", async () => {
  await using tmp = await tmpdir()
  const setup = await renderHistory(tmp.path)
  try {
    setup.a.append("ses_a", prompt("a-one"))
    setup.b.append("ses_b", prompt("b-one"))
    setup.a.append("ses_a", prompt("a-two"))

    expect(setup.a.move(-1, "")?.text).toBe("a-two")
    expect(setup.a.move(-1, "a-two")?.text).toBe("a-one")
    expect(setup.a.move(-1, "a-one")).toBeUndefined()
    expect(setup.b.move(-1, "")?.text).toBe("b-one")
    expect(setup.b.move(-1, "b-one")).toBeUndefined()
  } finally {
    setup.app.renderer.destroy()
  }
})

test("the home composer recalls every session's prompts", async () => {
  await using tmp = await tmpdir()
  const setup = await renderHistory(tmp.path)
  try {
    setup.a.append("ses_a", prompt("a-one"))
    setup.b.append("ses_b", prompt("b-one"))
    setup.home.append("ses_a", prompt("a-two"))

    expect(setup.home.move(-1, "")?.text).toBe("a-two")
    expect(setup.home.move(-1, "a-two")?.text).toBe("b-one")
    expect(setup.home.move(-1, "b-one")?.text).toBe("a-one")
    expect(setup.a.move(-1, "")?.text).toBe("a-two")
  } finally {
    setup.app.renderer.destroy()
  }
})

test("keeps legacy unscoped history on the home composer", async () => {
  await using tmp = await tmpdir()
  const legacy = JSON.stringify(prompt("legacy")) + "\n"
  const setup = await renderHistory(tmp.path, legacy)
  try {
    expect((await waitForHistory(setup.home))?.text).toBe("legacy")

    expect(setup.a.move(-1, "")).toBeUndefined()
    expect(setup.home.move(1, "legacy")?.text).toBe("")
  } finally {
    setup.app.renderer.destroy()
  }
})

test("skips a prompt repeating the newest entry and recalls one sent to two sessions in a row once", async () => {
  await using tmp = await tmpdir()
  const setup = await renderLoadedHistory(tmp.path)
  try {
    setup.home.append("ses_a", prompt("sent"))
    await persisted(tmp.path, 2)
    setup.a.append("ses_a", prompt("sent"))
    setup.b.append("ses_b", prompt("sent"))

    expect(setup.home.move(-1, "")).toStrictEqual({ ...prompt("sent"), skills: [] })
    expect(setup.home.move(-1, "sent")?.text).toBe("earlier")
    expect(setup.a.move(-1, "")?.text).toBe("sent")
    expect(setup.a.move(-1, "sent")).toBeUndefined()
    expect(await persisted(tmp.path, 3)).toEqual([
      earlier,
      { ...prompt("sent"), sessionID: "ses_a" },
      { ...prompt("sent"), sessionID: "ses_b" },
    ])
  } finally {
    setup.app.renderer.destroy()
  }
})

test("recalls every session's prompts in send order when a prompt is resent after another session's", async () => {
  await using tmp = await tmpdir()
  const setup = await renderHistory(tmp.path)
  try {
    setup.a.append("ses_a", prompt("continue"))
    setup.b.append("ses_b", prompt("fix tests"))
    setup.a.append("ses_a", prompt("continue"))

    expect(setup.home.move(-1, "")?.text).toBe("continue")
    expect(setup.home.move(-1, "continue")?.text).toBe("fix tests")
    expect(setup.home.move(-1, "fix tests")?.text).toBe("continue")
    expect(setup.home.move(-1, "continue")).toBeUndefined()
  } finally {
    setup.app.renderer.destroy()
  }
})

test("records a prompt resent after another session's and recalls it once in its session", async () => {
  await using tmp = await tmpdir()
  const setup = await renderLoadedHistory(tmp.path)
  try {
    setup.a.append("ses_a", prompt("continue"))
    await persisted(tmp.path, 2)
    setup.b.append("ses_b", prompt("fix tests"))
    await persisted(tmp.path, 3)
    setup.a.append("ses_a", prompt("continue"))

    expect(setup.a.move(-1, "")?.text).toBe("continue")
    expect(setup.a.move(-1, "continue")).toBeUndefined()
    expect(await persisted(tmp.path, 4)).toEqual([
      earlier,
      { ...prompt("continue"), sessionID: "ses_a" },
      { ...prompt("fix tests"), sessionID: "ses_b" },
      { ...prompt("continue"), sessionID: "ses_a" },
    ])
  } finally {
    setup.app.renderer.destroy()
  }
})

test("a busy session does not evict another session's prompts", async () => {
  await using tmp = await tmpdir()
  const setup = await renderHistory(tmp.path)
  try {
    setup.a.append("ses_a", prompt("a-only"))
    Array.from({ length: MAX_HISTORY_ENTRIES + 5 }, (_, index) => setup.b.append("ses_b", prompt(`b-${index}`)))

    expect(setup.a.move(-1, "")?.text).toBe("a-only")
    const recalled = Array.from({ length: MAX_HISTORY_ENTRIES + 1 }, () => setup.b.move(-1, "")?.text)
    expect(recalled.at(-2)).toBe("b-5")
    expect(recalled.at(-1)).toBeUndefined()
  } finally {
    setup.app.renderer.destroy()
  }
})

test("reset clears browsing position and live draft, and move returns a deep copy", async () => {
  await using tmp = await tmpdir()
  const setup = await renderHistory(tmp.path)
  try {
    setup.home.append(undefined, {
      text: "[Pasted ~3 lines] ",
      files: [],
      agents: [],
      pasted: [{ text: "a\nb\nc", source: { start: 0, end: 17, text: "[Pasted ~3 lines]" } }],
    })

    const recalled = setup.home.move(-1, "unsent draft")
    expect(recalled?.text).toBe("[Pasted ~3 lines] ")
    recalled!.pasted[0]!.source.start = 99
    recalled!.pasted.push({ text: "extra", source: { start: 0, end: 5, text: "extra" } })

    setup.home.reset()
    expect(setup.home.move(1, "")).toBeUndefined()

    const again = setup.home.move(-1, "fresh draft")
    expect(again?.pasted).toEqual([{ text: "a\nb\nc", source: { start: 0, end: 17, text: "[Pasted ~3 lines]" } }])
    expect(setup.home.move(1, "[Pasted ~3 lines] ")?.text).toBe("fresh draft")
  } finally {
    setup.app.renderer.destroy()
  }
})

async function renderHistory(root: string, persisted?: string) {
  const state = path.join(root, "state")
  await mkdir(state, { recursive: true })
  if (persisted) await Bun.write(path.join(state, "prompt-history.jsonl"), persisted)
  let histories: Record<"home" | "a" | "b", ReturnType<typeof usePromptHistory>>

  function Consumer() {
    histories = {
      home: usePromptHistory(() => undefined),
      a: usePromptHistory(() => "ses_a"),
      b: usePromptHistory(() => "ses_b"),
    }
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
  return { app, ...histories! }
}

// A load still in flight replaces entries appended before it resolves, so this waits for it to rewrite the file
// without its corrupt line.
async function renderLoadedHistory(root: string) {
  const setup = await renderHistory(root, JSON.stringify(earlier) + "\ncorrupt\n")
  const file = path.join(root, "state", "prompt-history.jsonl")
  const deadline = Date.now() + 5_000
  while ((await Bun.file(file).text()).includes("corrupt") && Date.now() < deadline) await Bun.sleep(5)
  return setup
}

async function waitForHistory(history: ReturnType<typeof usePromptHistory>) {
  for (const _ of Array.from({ length: 100 })) {
    const item = history.move(-1, "")
    if (item) return item
    await Bun.sleep(1)
  }
}

// Waits up to 5s for `count` entries to land, then returns what the file holds.
async function persisted(root: string, count: number) {
  const file = path.join(root, "state", "prompt-history.jsonl")
  const read = async () =>
    (
      await Bun.file(file)
        .text()
        .catch(() => "")
    )
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line))
  const deadline = Date.now() + 5_000
  while ((await read()).length < count && Date.now() < deadline) await Bun.sleep(5)
  return read()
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
        history = usePromptHistory(() => undefined)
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
          await (toStash ? stash!.push({ prompt }) : history!.append(undefined, prompt))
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

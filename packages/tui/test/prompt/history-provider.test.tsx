/** @jsxImportSource @opentui/solid */
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { mkdir } from "node:fs/promises"
import path from "node:path"
import { TuiPathsProvider } from "../../src/context/runtime"
import { MAX_HISTORY_ENTRIES, PromptHistoryProvider, usePromptHistory } from "../../src/prompt/history"
import { tmpdir } from "../fixture/fixture"

const prompt = (text: string) => ({ text, files: [], agents: [], pasted: [] })
const earlier = { ...prompt("earlier"), sessionID: "ses_c" }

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

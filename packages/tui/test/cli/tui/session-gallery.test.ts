import { expect, test } from "bun:test"
import type { SessionMessageInfo } from "@opencode/client"
import { createRoot, createSignal } from "solid-js"
import { createSessionGallery } from "../../../src/routes/session/gallery"

// Runs the checks' promise chains to the end; they wait on nothing else.
const settle = () => new Promise((resolve) => setImmediate(resolve))

const reply = (id: string, text: string): SessionMessageInfo => ({
  type: "assistant",
  id,
  time: { created: 0, completed: 1 },
  agent: "build",
  model: { id: "model", providerID: "provider" },
  content: [{ type: "text", text }],
})

/** A gallery of `initial` against a remote server whose file checks and retry timers the test answers and runs. */
function remoteGallery(initial: SessionMessageInfo[]) {
  const checks: { file: string; answer: PromiseWithResolvers<boolean> }[] = []
  const timers: { delay: number; run: () => void; cancelled: boolean }[] = []
  // Like the session store, which keeps message objects across updates and reconnects.
  const [messages, setMessages] = createSignal(initial)
  const [connected, setConnected] = createSignal(true)
  const gallery = createSessionGallery(messages, () => ({ directory: "/work" }), {
    localServer: false,
    connected,
    exists: (file) => {
      const answer = Promise.withResolvers<boolean>()
      checks.push({ file, answer })
      return answer.promise
    },
    schedule: (run, delay) => {
      const timer = { delay, run, cancelled: false }
      timers.push(timer)
      return () => (timer.cancelled = true)
    },
  })
  return {
    gallery,
    checks,
    timers,
    setMessages,
    setConnected,
    checked: () => checks.map((check) => check.file),
    ids: () => gallery().map((item) => item.id),
    async add(...replies: SessionMessageInfo[]) {
      setMessages([...messages(), ...replies])
      await settle()
    },
    async answer(index: number, exists: boolean | Error) {
      if (exists instanceof Error) checks[index]!.answer.reject(exists)
      else checks[index]!.answer.resolve(exists)
      await settle()
    },
  }
}

test("collects only a changed message's media again", () => {
  let reads = 0
  // Counts each time the gallery reads a message's files.
  const user = (id: string): SessionMessageInfo => ({
    type: "user",
    id,
    text: "",
    time: { created: 0 },
    get files() {
      reads++
      return [{ data: "AAAA", mime: "image/png", source: { type: "inline" as const }, name: `${id}.png` }]
    },
  })
  const first = user("a")

  createRoot((dispose) => {
    const remote = remoteGallery([first, user("b")])
    expect(remote.gallery().map((item) => item.name)).toEqual(["a.png", "b.png"])

    remote.setMessages([first, user("c")])
    expect(remote.gallery().map((item) => item.name)).toEqual(["a.png", "c.png"])
    expect(reads).toBe(3)
    dispose()
  })
})

test("shares checks of a named file, and checks it again after a reconnect only when it had no answer", async () => {
  await createRoot(async (dispose) => {
    const remote = remoteGallery([
      reply("prose", "Prose about mp4 files and .mov"),
      reply("plan", "Rendering a.mp4 and later.mp4"),
      reply("again", "Still a.mp4 and later.mp4"),
    ])
    // Checks start once the collection that asks for them is done. Prose names no file, and replies that ask before a
    // check starts share it.
    await settle()
    expect(remote.checked()).toEqual(["/work/a.mp4", "/work/later.mp4"])

    // Replies that ask while a check runs share one more check after it, which runs only if that found nothing.
    await remote.add(reply("late", "Still later.mp4"), reply("later", "Still later.mp4 and a.mp4"))
    await remote.answer(0, true)
    expect(remote.ids()).toEqual(["plan:text:0:0", "again:text:0:0", "later:text:0:1"])
    expect(remote.checks).toHaveLength(2)
    await remote.answer(1, false)
    expect(remote.checked()).toEqual(["/work/a.mp4", "/work/later.mp4", "/work/later.mp4"])
    await remote.answer(2, false)

    // A check that fails without an answer is asked again once the client reconnects, and not while it is away. A
    // file found missing is not asked again.
    await remote.add(reply("flaky", "Saved b.mp4"))
    expect(remote.checked().at(-1)).toBe("/work/b.mp4")
    await remote.answer(3, new Error("offline"))
    remote.setConnected(false)
    await settle()
    expect(remote.checks).toHaveLength(4)
    remote.setConnected(true)
    await settle()
    expect(remote.checked().slice(3)).toEqual(["/work/b.mp4", "/work/b.mp4"])
    await remote.answer(4, true)

    // A later step renders the planned file, and the reply that names it again finds it for every reply.
    await remote.add(reply("done", "Saved later.mp4"))
    expect(remote.checked().at(-1)).toBe("/work/later.mp4")
    await remote.answer(5, true)
    expect(remote.ids()).toEqual([
      "plan:text:0:0",
      "plan:text:0:1",
      "again:text:0:0",
      "again:text:0:1",
      "late:text:0:0",
      "later:text:0:0",
      "later:text:0:1",
      "flaky:text:0:0",
      "done:text:0:0",
    ])
    dispose()
  })
})

test("checks again after a delay that doubles to a minute when a check fails without an answer, until disposed", async () => {
  await createRoot(async (dispose) => {
    const remote = remoteGallery([reply("saved", "Saved out.mp4")])
    await settle()
    for (const _ of Array.from({ length: 6 })) {
      await remote.answer(remote.checks.length - 1, new Error("unavailable"))
      remote.timers.at(-1)!.run()
      await settle()
    }
    expect(remote.timers.map((timer) => timer.delay)).toEqual([5_000, 10_000, 20_000, 40_000, 60_000, 60_000])
    expect(remote.checks).toHaveLength(7)

    // An answer that the file is missing is final.
    await remote.answer(6, false)
    expect(remote.timers).toHaveLength(6)
    expect(remote.gallery()).toEqual([])

    // Disposing cancels a pending retry.
    await remote.add(reply("next", "Saved b.mp4"))
    await remote.answer(7, new Error("unavailable"))
    expect(remote.timers.at(-1)!.cancelled).toBe(false)
    dispose()
    expect(remote.timers.at(-1)!.cancelled).toBe(true)
  })
})

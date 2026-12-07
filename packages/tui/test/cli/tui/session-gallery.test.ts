import { expect, test } from "bun:test"
import type { SessionMessageAssistant, SessionMessageInfo } from "@opencode/client"
import { ManualClock } from "@opentui/core/testing"
import FastCheck from "fast-check"
import { createRoot, createSignal } from "solid-js"
import { collectSessionMedia, type MediaItem } from "../../../src/component/media/model"
import { createSessionGallery, galleryMessages, inPart } from "../../../src/routes/session/gallery"
import { groupRefs } from "../../../src/routes/session/grouping/session"
import { reduceSessionRows, resolvePart } from "../../../src/routes/session/rows"

const location = { directory: "/work" }
const files = ["/work/a.mp4", "/work/clips/b.mov", "/work/c.m4v"]
const mentions = FastCheck.array(FastCheck.nat(files.length - 1), { maxLength: 3 })
const saved = (mentions: number[]) => `Saved ${mentions.map((file) => files[file]).join(" and ") || "nothing"}.`
const reply = (id: string, finished: boolean, content: SessionMessageAssistant["content"]): SessionMessageAssistant => {
  const time = finished ? { created: 0, completed: 1 } : { created: 0 }
  return { type: "assistant", id, time, agent: "build", model: { id: "model", providerID: "provider" }, content }
}
// Runs the checks' promise chains to the end; they wait on nothing else.
const settle = () => new Promise((resolve) => setImmediate(resolve))
// What the gallery did: the checks it made, and the retries it scheduled.
const run = () => ({ checks: [] as string[], delays: [] as number[], overlaps: [] as string[] })

test("checks each named file once at a time, retries with backoff, and shows exactly the files found", async () => {
  const operation = FastCheck.record({
    // Repeats weigh the choice: failed checks, retried with backoff, are the most varied.
    type: FastCheck.constantFrom(..."add add queue revert rich connection advance answer answer answer".split(" ")),
    finished: FastCheck.boolean(),
    parts: FastCheck.array(mentions, { minLength: 1, maxLength: 3 }),
    index: FastCheck.nat(),
    answer: FastCheck.constantFrom("found", "missing", "failed", "failed"),
    ms: FastCheck.oneof(FastCheck.constantFrom(5_000, 10_000, 60_000), FastCheck.integer({ min: 0, max: 70_000 })),
  })
  await FastCheck.assert(
    FastCheck.asyncProperty(FastCheck.array(operation, { maxLength: 60, size: "max" }), (operations) =>
      createRoot(async (dispose) => {
        const clock = new ManualClock()
        const running = new Map<string, PromiseWithResolvers<boolean>>()
        const actual = run()
        const [input, setInput] = createSignal<Parameters<typeof galleryMessages>>([[], true, undefined, []])
        const [connected, setConnected] = createSignal(true)
        const shown = () => galleryMessages(...input())
        const gallery = createSessionGallery(shown, () => location, {
          localServer: false,
          connected,
          exists(name) {
            if (running.has(name) || found(name)) actual.overlaps.push(name)
            actual.checks.push(name)
            running.set(name, Promise.withResolvers())
            return running.get(name)!.promise
          },
          schedule(retry, delay) {
            actual.delays.push(delay)
            const timer = clock.setTimeout(retry, delay)
            return () => clock.clearTimeout(timer)
          },
        })

        // The model: a file is checked once at a time and never again once found. A shown, finished reply asks about
        // each file it names once while connected, and again after a check without an answer, once its retry fires or
        // the client reconnects. Asks before a check starts share it.
        const expected = run()
        type Memo = { names: string[]; asked: Set<string> }
        const known = new Map<string, { found: boolean; failures: number; running?: Memo[]; queued?: Memo[] }>()
        const file = (name: string) => known.get(name) ?? known.set(name, { found: false, failures: 0 }).get(name)!
        const found = (name: string) => file(name).found
        const memos = new Map<SessionMessageInfo, Memo>()
        const timers: { name: string; due: number }[] = []
        let [now, online, rich] = [0, true, true]
        // A memo collects again when a file it names changes, and asks about those it has not asked about.
        const collect = (memo: Memo) => {
          for (const name of memo.names.filter((name) => online && !found(name) && !memo.asked.has(name))) {
            memo.asked.add(name)
            ;(file(name).queued ??= []).push(memo)
          }
        }
        const naming = (name: string) => [...memos.values()].filter((memo) => memo.names.includes(name))
        const all: { message: SessionMessageInfo; names: string[]; queued: boolean }[] = []
        let revert: (typeof all)[number] | undefined

        let previous: readonly MediaItem[] = []
        for (const [step, op] of operations.entries()) {
          if (op.type === "add") {
            const content = op.parts.map((part) => ({ type: "text" as const, text: saved(part) }))
            // A streaming reply names no file yet.
            const names = op.finished ? [...new Set(op.parts.flat().map((file) => files[file]!))] : []
            all.push({
              message: reply(`msg_${String(step).padStart(2, "0")}`, op.finished, content),
              names,
              queued: false,
            })
          }
          const picked = all[op.index % all.length]
          if (op.type === "queue" && picked) picked.queued = !picked.queued
          if (op.type === "revert") revert = all[op.index % (all.length + 1)]
          if (op.type === "rich") rich = !rich
          const queued = all.filter((reply) => reply.queued).map((reply) => reply.message)
          setInput([all.map((reply) => reply.message), rich, revert?.message.id, queued])
          // The transcript shows, with rich media, the messages before the revert that are not queued.
          const visible = all.slice(0, revert && all.indexOf(revert)).filter((reply) => rich && !reply.queued)
          for (const message of memos.keys())
            if (!visible.some((reply) => reply.message === message)) memos.delete(message)
          for (const reply of visible.filter((reply) => !memos.has(reply.message))) {
            memos.set(reply.message, { names: reply.names, asked: new Set() })
            collect(memos.get(reply.message)!)
          }
          const answered = [...running.keys()].toSorted()[op.index % running.size]
          if (op.type === "answer" && answered) {
            const check = file(answered)
            if (op.answer === "failed") running.get(answered)!.reject(new Error("unavailable"))
            if (op.answer !== "failed") running.get(answered)!.resolve(op.answer === "found")
            running.delete(answered)
            if (op.answer === "found") check.found = true
            if (op.answer === "found") naming(answered).forEach(collect)
            if (op.answer === "failed") {
              expected.delays.push(Math.min(5_000 * 2 ** check.failures++, 60_000))
              timers.push({ name: answered, due: now + expected.delays.at(-1)! })
              check.running!.forEach((memo) => memo.asked.delete(answered))
            }
            check.running = undefined
          }
          if (op.type === "connection") {
            setConnected((online = !online))
            ;[...memos.values()].filter((memo) => memo.names.some((name) => !found(name))).forEach(collect)
          }
          if (op.type === "advance") {
            clock.advance(op.ms)
            now += op.ms
            const due = timers.filter((timer) => timer.due <= now).toSorted((a, b) => a.due - b.due)
            for (const timer of due) {
              timers.splice(timers.indexOf(timer), 1)
              naming(timer.name).forEach(collect)
            }
          }
          await settle()
          // A queued check starts once the one before it is answered; a file found by then needs none.
          for (const [name, check] of known) {
            if (!check.queued || check.running) continue
            if (!check.found) expected.checks.push(name)
            if (!check.found) check.running = check.queued
            check.queued = undefined
          }

          // The gallery holds what collecting the shown messages at once finds, and keeps the objects of the items it
          // already held, so strips keep their tiles.
          const kept = new Map(previous.map((item) => [item.id, item]))
          const replaced = gallery().filter((item) => kept.has(item.id) && kept.get(item.id) !== item)
          const messages = visible.map((reply) => reply.message)
          const media = collectSessionMedia(messages, location, { exists: found }, false)
          actual.checks.sort()
          expected.checks.sort()
          const result = { ...actual, timers: clock.pendingTimerCount, gallery: gallery(), replaced }
          expect(result).toEqual({ ...expected, timers: timers.length, gallery: media, replaced: [] })
          previous = gallery()
        }
        dispose()
        expect(clock.pendingTimerCount).toBe(0)
      }),
    ),
    { numRuns: 300 },
  )
})

test("each video a reply names shows once, under the first of its text parts naming it", () => {
  const part = FastCheck.record({
    type: FastCheck.constantFrom(..."text text blank reasoning tool".split(" ")),
    mentions,
  })
  FastCheck.assert(
    FastCheck.property(FastCheck.array(part, { maxLength: 8 }), (parts) => {
      const file = { type: "file" as const, uri: "data:image/png;base64,AAAA", mime: "image/png" }
      // Reasoning, and a blank text part, take no text row but are numbered.
      const content = parts.map((part, index): SessionMessageAssistant["content"][number] => {
        if (part.type === "text") return { type: "text", text: saved(part.mentions) }
        if (part.type === "blank") return { type: "text", text: " \n" }
        if (part.type === "reasoning") return { type: "reasoning", text: "Rendering a.mp4" }
        const state = { status: "completed" as const, input: {}, content: [file] as [typeof file] }
        return { type: "tool", id: `call_${index}`, name: "screenshot", time: { created: 0 }, state }
      })
      const message = reply("msg", true, content)
      // The transcript's text parts, by the part ids its rows give them.
      const texts = reduceSessionRows([message])
        .flatMap((row) => (row.type === "group" ? groupRefs(row, true) : row.type === "part" ? [row.ref] : []))
        .filter((ref) => resolvePart(message, ref.partID)?.type === "text")
      const placed = collectSessionMedia([message], location, { exists: () => true }, false).map((item) => [
        item.uri,
        texts.flatMap((ref) =>
          inPart("msg", ref.partID)(item) ? [content.indexOf(resolvePart(message, ref.partID)!)] : [],
        ),
      ])

      // A tool's files show under no text part.
      const named = new Set<string>()
      const expected = parts.flatMap((part, index) => {
        if (part.type === "tool") return [[file.uri, []]]
        if (part.type !== "text") return []
        const fresh = [...new Set(part.mentions.map((file) => files[file]!))].filter((file) => !named.has(file))
        fresh.forEach((file) => named.add(file))
        return fresh.map((file) => [`file://${file}`, [index]])
      })
      expect(placed).toEqual(expected)
    }),
    { numRuns: 300 },
  )
})

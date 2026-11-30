import { expect, test } from "bun:test"
import path from "path"
import { mkdir, mkdtemp, readdir, rm } from "fs/promises"
import { tmpdir } from "os"
import FastCheck from "fast-check"
import { appendText, readJson, readText, writeJsonAtomic, writeText } from "../../src/util/persistence"

test("persistence creates parent directories and supports text, append, and JSON", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "opencode-tui-persistence-"))
  try {
    const textPath = path.join(root, "nested", "state.jsonl")
    await writeText(textPath, "one\n")
    await appendText(textPath, "two\n")
    expect(await readText(textPath)).toBe("one\ntwo\n")

    const jsonPath = path.join(root, "other", "state.json")
    await writeJsonAtomic(jsonPath, { value: 1 })
    expect(await readJson<{ value: number }>(jsonPath)).toEqual({ value: 1 })
    await writeJsonAtomic(jsonPath, { value: 2 })
    expect(await readJson<{ value: number }>(jsonPath)).toEqual({ value: 2 })
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

// A blocked file is a directory with an entry, which a rewrite fails to rename over after writing its temporary file
// and an append fails to open. Windows retries a refused rename for about 200ms, so there no file is blocked.
const block = FastCheck.constantFrom(false, false, process.platform !== "win32")
const call = FastCheck.tuple(FastCheck.nat(2), FastCheck.boolean(), FastCheck.string({ maxLength: 4 }))
const batch = FastCheck.tuple(FastCheck.tuple(block, block, block), FastCheck.array(call, { maxLength: 12 }))

test("concurrent writes and appends to a file land in call order, and one that fails leaves no partial file", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "opencode-tui-persistence-"))
  try {
    await FastCheck.assert(
      FastCheck.asyncProperty(FastCheck.array(batch, { minLength: 1, maxLength: 4 }), async (batches) => {
        const directory = await mkdtemp(path.join(root, "run-"))
        const files = [0, 1, 2].map((index) => path.join(directory, `${index}.jsonl`))
        // Each file's text with its calls run one at a time, or undefined while it does not exist.
        const model = files.map((): string | undefined => undefined)
        let blocked = [false, false, false]
        for (const [next, calls] of batches) {
          for (const [index, file] of files.entries()) {
            if (next[index] === blocked[index]) continue
            model[index] = undefined
            await rm(file, { recursive: true, force: true })
            if (next[index]) await mkdir(path.join(file, "entry"), { recursive: true })
          }
          blocked = next
          const settled = await Promise.allSettled(
            calls.map(([index, append, text]) => (append ? appendText : writeText)(files[index]!, text)),
          )
          for (const [index, append, text] of calls)
            if (!blocked[index]) model[index] = (append ? (model[index] ?? "") : "") + text
          expect([
            settled.map((result) => result.status),
            await Promise.all(files.map((file) => readText(file).catch(() => undefined))),
            (await readdir(directory, { recursive: true })).filter((name) => name.endsWith(".tmp")),
          ]).toEqual([calls.map(([index]) => (blocked[index] ? "rejected" : "fulfilled")), model, []])
        }
      }),
      { numRuns: 100 },
    )
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

import { describe, expect } from "bun:test"
import { lstat, mkdir, readFile, readdir, stat, symlink, truncate, utimes, writeFile } from "node:fs/promises"
import path from "node:path"
import { Duration, Effect, Option } from "effect"
import { TestClock } from "effect/testing"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { CodeModeSnapshotFile } from "@opencode/core/codemode/snapshot-file"
import { CodeModeSnapshots } from "@opencode/core/codemode/snapshots"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { withTempDir } from "../fixture/tmpdir"
import { it } from "../lib/effect"

const withStore = <A, E, R>(body: (store: CodeModeSnapshots.Interface, root: string) => Effect.Effect<A, E, R>) =>
  withTempDir((tmp) => {
    const cache = path.join(tmp.path, "cache")
    const layer = AppNodeBuilder.build(LayerNode.group([CodeModeSnapshotFile.node]), [
      Global.node.replace(Global.layerWith({ cache, state: path.join(tmp.path, "state") })),
    ])
    return Effect.gen(function* () {
      const store = yield* CodeModeSnapshots.Service
      return yield* body(store, path.join(cache, CodeModeSnapshotFile.DIRECTORY))
    }).pipe(Effect.provide(layer))
  })

// A file in the snapshot format around `json`, which needn't be valid JSON or UTF-8.
const rawSnapshot = (json: Uint8Array, bytes = Uint8Array.of(1)) => {
  const magic = new TextEncoder().encode(CodeModeSnapshotFile.MAGIC)
  const content = new Uint8Array(magic.length + 5 + json.length + bytes.length)
  content.set(magic)
  content[magic.length] = CodeModeSnapshotFile.VERSION
  new DataView(content.buffer).setUint32(magic.length + 1, json.length, true)
  content.set(json, magic.length + 5)
  content.set(bytes, magic.length + 5 + json.length)
  return content
}

const header = (runID: string): CodeModeSnapshots.Header => ({
  fingerprint: "build-fingerprint",
  runID,
  sessionID: "ses_test",
  state: {
    steps: [{ key: "call_1", status: "completed" }],
    rows: { call_1: { attempts: 1 } },
    diffs: { "src/app.ts": "baseline" },
  },
})

const snapshot = (root: string, runID: string) => path.join(root, runID + ".snapshot")

const exists = (file: string) =>
  Effect.promise(() =>
    stat(file).then(
      () => true,
      () => false,
    ),
  )

describe("CodeModeSnapshotFile", () => {
  it.live("round trips the header and the snapshot bytes", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        const bytes = Uint8Array.of(0, 1, 2, 255)
        yield* store.write("run_round_trip", header("run_round_trip"), bytes)
        const found = yield* store.read("run_round_trip")
        expect(Option.isSome(found)).toBe(true)
        if (Option.isNone(found)) return
        expect(found.value.header).toEqual(header("run_round_trip"))
        expect(Array.from(found.value.bytes)).toEqual([0, 1, 2, 255])
        expect(yield* Effect.promise(() => readdir(root))).toEqual(["run_round_trip.snapshot"])
      }),
    ),
  )

  it.live("reads a missing file as none and removes a file without failing", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        expect(Option.isNone(yield* store.read("run_missing"))).toBe(true)
        yield* store.remove("run_missing")

        yield* store.write("run_removed", header("run_removed"), Uint8Array.of(1))
        yield* store.remove("run_removed")
        expect(Option.isNone(yield* store.read("run_removed"))).toBe(true)
        expect(yield* exists(snapshot(root, "run_removed"))).toBe(false)
      }),
    ),
  )

  it.live("reads a truncated, foreign or newer file as none and deletes it", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        const file = snapshot(root, "run_bad")
        yield* store.write("run_bad", header("run_bad"), Uint8Array.of(1, 2, 3))
        const valid = yield* Effect.promise(() => readFile(file))

        const cases = [
          // Shorter than the fixed prefix, and ending inside the header the length points past.
          valid.subarray(0, 16),
          valid.subarray(0, CodeModeSnapshotFile.MAGIC.length + 9),
          Uint8Array.from(valid, (byte, index) => (index === 0 ? byte + 1 : byte)),
          Uint8Array.from(valid, (byte, index) =>
            index === CodeModeSnapshotFile.MAGIC.length ? CodeModeSnapshotFile.VERSION + 1 : byte,
          ),
        ]
        for (const bytes of cases) {
          yield* store.write("run_bad", header("run_bad"), Uint8Array.of(1, 2, 3))
          yield* Effect.promise(() => writeFile(file, bytes))
          expect(Option.isNone(yield* store.read("run_bad"))).toBe(true)
          expect(yield* exists(file)).toBe(false)
        }

        yield* store.write("run_bad", header("run_bad"), Uint8Array.of(1, 2, 3))
        yield* Effect.promise(() => truncate(file, CodeModeSnapshotFile.MAX_BYTES + 1))
        expect(Option.isNone(yield* store.read("run_bad"))).toBe(true)
        expect(yield* exists(file)).toBe(false)
      }),
    ),
  )

  it.live("leaves no temporary or partial file when the write cannot replace its destination", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        yield* Effect.promise(() => mkdir(snapshot(root, "run_blocked"), { recursive: true }))
        const error = yield* store.write("run_blocked", header("run_blocked"), Uint8Array.of(1, 2, 3)).pipe(Effect.flip)
        expect(error).toBeInstanceOf(CodeModeSnapshots.WriteError)
        expect((yield* Effect.promise(() => readdir(root))).toSorted()).toEqual(["run_blocked.snapshot"])
      }),
    ),
  )

  it.live("refuses a snapshot over the size cap without writing a file", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        const bytes = new Uint8Array(CodeModeSnapshotFile.MAX_BYTES + 1)
        const error = yield* store.write("run_large", header("run_large"), bytes).pipe(Effect.flip)
        expect(error).toBeInstanceOf(CodeModeSnapshots.TooLargeError)
        if (!(error instanceof CodeModeSnapshots.TooLargeError)) return
        expect(error.size).toBeGreaterThan(CodeModeSnapshotFile.MAX_BYTES)
        expect(error.max).toBe(CodeModeSnapshotFile.MAX_BYTES)
        expect(yield* exists(snapshot(root, "run_large"))).toBe(false)
      }),
    ),
  )

  it.live("sweeps unkept and expired files and only old temporary files", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        yield* Effect.forEach(
          ["run_keep", "run_drop", "run_expired"],
          (runID) => store.write(runID, header(runID), Uint8Array.of(1)),
          { discard: true },
        )
        const now = Date.now()
        const expired = new Date(now - Duration.toMillis(Duration.days(8)))
        const oldTemporary = new Date(now - Duration.toMillis(Duration.hours(2)))
        yield* Effect.promise(() => utimes(snapshot(root, "run_drop"), oldTemporary, oldTemporary))
        const partial = path.join(root, "run_partial.tmp")
        const writing = path.join(root, "run_writing.tmp")
        yield* Effect.promise(() => writeFile(partial, "partial"))
        yield* Effect.promise(() => writeFile(writing, "being written"))
        yield* Effect.promise(() => writeFile(path.join(root, "notes.txt"), "not a snapshot"))
        yield* Effect.promise(() => utimes(snapshot(root, "run_expired"), expired, expired))
        yield* Effect.promise(() => utimes(partial, oldTemporary, oldTemporary))

        yield* store.sweep({ keep: Effect.succeed(new Set(["run_keep"])) })

        expect(yield* exists(snapshot(root, "run_keep"))).toBe(true)
        expect(yield* exists(snapshot(root, "run_drop"))).toBe(false)
        expect(yield* exists(snapshot(root, "run_expired"))).toBe(false)
        expect(yield* exists(partial)).toBe(false)
        expect(yield* exists(writing)).toBe(true)
        expect(yield* exists(path.join(root, "notes.txt"))).toBe(true)
      }),
    ),
  )

  it.live("keeps its directory under the cache directory", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        expect(path.basename(path.dirname(root))).toBe("cache")
        yield* store.write("run_cache", header("run_cache"), Uint8Array.of(1))
        expect(yield* exists(snapshot(root, "run_cache"))).toBe(true)
      }),
    ),
  )

  it.live("fails with a typed error when the directory cannot be created", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        yield* Effect.promise(() => mkdir(path.dirname(root), { recursive: true }))
        yield* Effect.promise(() => writeFile(root, "a file where the directory belongs"))
        const error = yield* store.write("run_nodir", header("run_nodir"), Uint8Array.of(1)).pipe(Effect.flip)
        expect(error).toBeInstanceOf(CodeModeSnapshots.WriteError)
      }),
    ),
  )

  it.live("refuses unsafe run IDs on write, read and remove", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        yield* store.write("run_safe", header("run_safe"), Uint8Array.of(1))
        for (const runID of ["", ".", "..", "a/b", "a\\b", "a\0b"]) {
          const error = yield* store.write(runID, header(runID), Uint8Array.of(1)).pipe(Effect.flip)
          expect(error).toBeInstanceOf(CodeModeSnapshots.WriteError)
          expect(Option.isNone(yield* store.read(runID))).toBe(true)
          yield* store.remove(runID)
        }
        expect(yield* Effect.promise(() => readdir(root))).toEqual(["run_safe.snapshot"])
      }),
    ),
  )

  it.live("overwrites a run ID's snapshot", () =>
    withStore((store) =>
      Effect.gen(function* () {
        yield* store.write("run_over", header("run_over"), Uint8Array.of(1))
        yield* store.write("run_over", { ...header("run_over"), fingerprint: "next" }, Uint8Array.of(2, 3))
        const found = yield* store.read("run_over")
        expect(Option.map(found, (saved) => saved.header.fingerprint)).toEqual(Option.some("next"))
        expect(Option.map(found, (saved) => Array.from(saved.bytes))).toEqual(Option.some([2, 3]))
      }),
    ),
  )

  it.live("reads a header that is bad JSON, invalid, empty or not UTF-8 as none and deletes it", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        const file = snapshot(root, "run_header")
        const encode = (text: string) => new TextEncoder().encode(text)
        const valid = encode(JSON.stringify(header("run_header")))
        const invalidUtf8 = Uint8Array.from([...valid.subarray(0, 16), 0xff, ...valid.subarray(16)])
        const cases = [
          encode("{not json"),
          encode(JSON.stringify({ runID: "run_header" })),
          new Uint8Array(0),
          invalidUtf8,
        ]
        for (const json of cases) {
          yield* store.write("run_header", header("run_header"), Uint8Array.of(1))
          yield* Effect.promise(() => writeFile(file, rawSnapshot(json)))
          expect(Option.isNone(yield* store.read("run_header"))).toBe(true)
          expect(yield* exists(file)).toBe(false)
        }
      }),
    ),
  )

  it.live("reads a snapshot whose header names another run as none and deletes it", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        yield* store.write("run_a", header("run_a"), Uint8Array.of(1))
        const content = yield* Effect.promise(() => readFile(snapshot(root, "run_a")))
        yield* Effect.promise(() => writeFile(snapshot(root, "run_b"), content))
        expect(Option.isNone(yield* store.read("run_b"))).toBe(true)
        expect(yield* exists(snapshot(root, "run_b"))).toBe(false)
        expect(Option.isSome(yield* store.read("run_a"))).toBe(true)
      }),
    ),
  )

  it.live("keeps an unkept snapshot written within the grace window", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        yield* store.write("run_fresh", header("run_fresh"), Uint8Array.of(1))
        yield* store.sweep({ keep: Effect.succeed(new Set()) })
        expect(yield* exists(snapshot(root, "run_fresh"))).toBe(true)
      }),
    ),
  )

  it.live("sweeps with a custom maxAge", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        yield* store.write("run_hour", header("run_hour"), Uint8Array.of(1))
        const old = new Date(Date.now() - Duration.toMillis(Duration.hours(2)))
        yield* Effect.promise(() => utimes(snapshot(root, "run_hour"), old, old))
        yield* store.sweep({ keep: Effect.succeed(new Set(["run_hour"])), maxAge: Duration.hours(3) })
        expect(yield* exists(snapshot(root, "run_hour"))).toBe(true)
        yield* store.sweep({ keep: Effect.succeed(new Set(["run_hour"])), maxAge: Duration.hours(1) })
        expect(yield* exists(snapshot(root, "run_hour"))).toBe(false)
      }),
    ),
  )

  it.live("does not evaluate keep when there is no snapshot or temporary file", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        yield* store.sweep({ keep: Effect.die("keep should not run") })
        yield* Effect.promise(() => mkdir(root, { recursive: true }))
        yield* Effect.promise(() => writeFile(path.join(root, "notes.txt"), "not a snapshot"))
        yield* store.sweep({ keep: Effect.die("keep should not run") })
      }),
    ),
  )

  it.live("evaluates keep only for snapshots whose age leaves them undecided", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        const now = Date.now()
        const expired = new Date(now - Duration.toMillis(Duration.days(8)))
        const aged = new Date(now - Duration.toMillis(Duration.hours(2)))
        const partial = path.join(root, "run_partial.tmp")
        yield* store.write("run_fresh", header("run_fresh"), Uint8Array.of(1))
        yield* store.write("run_expired", header("run_expired"), Uint8Array.of(1))
        yield* Effect.promise(() => writeFile(partial, "partial"))
        yield* Effect.promise(() => utimes(snapshot(root, "run_expired"), expired, expired))
        yield* Effect.promise(() => utimes(partial, aged, aged))

        yield* store.sweep({ keep: Effect.die("keep should not run") })
        expect(yield* Effect.promise(() => readdir(root))).toEqual(["run_fresh.snapshot"])

        yield* store.write("run_a", header("run_a"), Uint8Array.of(1))
        yield* store.write("run_b", header("run_b"), Uint8Array.of(1))
        yield* Effect.promise(() => utimes(snapshot(root, "run_a"), aged, aged))
        yield* Effect.promise(() => utimes(snapshot(root, "run_b"), aged, aged))
        let lookups = 0
        yield* store.sweep({
          keep: Effect.sync(() => {
            lookups++
            return new Set(["run_a"])
          }),
        })
        expect(lookups).toBe(1)
        expect((yield* Effect.promise(() => readdir(root))).toSorted()).toEqual([
          "run_a.snapshot",
          "run_fresh.snapshot",
        ])
      }),
    ),
  )

  it.live("sweeps before the directory exists", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        yield* store.sweep({ keep: Effect.succeed(new Set()) })
        expect(yield* exists(root)).toBe(false)
      }),
    ),
  )

  it.effect("measures age by the Effect clock", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        yield* store.write("run_clock", header("run_clock"), Uint8Array.of(1))
        yield* TestClock.setTime(Date.now() + Duration.toMillis(Duration.days(8)))
        yield* store.sweep({ keep: Effect.succeed(new Set(["run_clock"])) })
        expect(yield* exists(snapshot(root, "run_clock"))).toBe(false)
      }),
    ),
  )

  describe.skipIf(process.platform === "win32")("unreadable files", () => {
    it.live("keeps a file it could not read", () =>
      withStore((store, root) =>
        Effect.gen(function* () {
          const target = path.join(root, "target")
          yield* Effect.promise(() => mkdir(target, { recursive: true }))
          yield* Effect.promise(() => symlink(target, snapshot(root, "run_unreadable")))
          expect(Option.isNone(yield* store.read("run_unreadable"))).toBe(true)
          expect(
            yield* Effect.promise(() =>
              lstat(snapshot(root, "run_unreadable")).then(
                () => true,
                () => false,
              ),
            ),
          ).toBe(true)
        }),
      ),
    )

    it.live("reads an entry that is not a regular file as none without opening it", () =>
      withStore((store, root) =>
        Effect.gen(function* () {
          yield* Effect.promise(() => mkdir(root, { recursive: true }))
          // Reading a FIFO with no writer would block forever.
          yield* Effect.sync(() => Bun.spawnSync(["mkfifo", snapshot(root, "run_fifo")]))
          expect(Option.isNone(yield* store.read("run_fifo").pipe(Effect.timeout("2 seconds")))).toBe(true)
          expect(yield* exists(snapshot(root, "run_fifo"))).toBe(true)
        }),
      ),
    )
  })

  describe.skipIf(process.platform === "win32")("permissions", () => {
    it.live("keeps the snapshot directory and file private to the user", () =>
      withStore((store, root) =>
        Effect.gen(function* () {
          yield* store.write("run_private", header("run_private"), Uint8Array.of(1))
          expect((yield* Effect.promise(() => stat(root))).mode & 0o777).toBe(0o700)
          expect((yield* Effect.promise(() => stat(snapshot(root, "run_private")))).mode & 0o777).toBe(0o600)
        }),
      ),
    )
  })
})

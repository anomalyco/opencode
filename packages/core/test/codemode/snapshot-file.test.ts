import { describe, expect } from "bun:test"
import { lstat, mkdir, readFile, readdir, stat, symlink, truncate, utimes, writeFile } from "node:fs/promises"
import path from "node:path"
import { Duration, Effect, Exit, Option } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { CodeModeSnapshotFile } from "@opencode/core/codemode/snapshot-file"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { withTempDir } from "../fixture/tmpdir"
import { it } from "../lib/effect"

const withStore = <A, E, R>(body: (store: CodeModeSnapshotFile.Interface, root: string) => Effect.Effect<A, E, R>) =>
  withTempDir((tmp) => {
    const state = path.join(tmp.path, "state")
    const layer = AppNodeBuilder.build(LayerNode.group([CodeModeSnapshotFile.node]), [
      Global.node.replace(Global.layerWith({ state })),
    ])
    return Effect.gen(function* () {
      const store = yield* CodeModeSnapshotFile.Service
      return yield* body(store, path.join(state, CodeModeSnapshotFile.DIRECTORY))
    }).pipe(Effect.provide(layer))
  })

const header = (runID: string): CodeModeSnapshotFile.Header => ({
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
        const exit = yield* store.write("run_blocked", header("run_blocked"), Uint8Array.of(1, 2, 3)).pipe(Effect.exit)
        expect(Exit.isFailure(exit)).toBe(true)
        expect((yield* Effect.promise(() => readdir(root))).toSorted()).toEqual(["run_blocked.snapshot"])
      }),
    ),
  )

  it.live("refuses a snapshot over the size cap without writing a file", () =>
    withStore((store, root) =>
      Effect.gen(function* () {
        const bytes = new Uint8Array(CodeModeSnapshotFile.MAX_BYTES + 1)
        const error = yield* store.write("run_large", header("run_large"), bytes).pipe(Effect.flip)
        expect(error).toBeInstanceOf(CodeModeSnapshotFile.TooLargeError)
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
        const partial = path.join(root, "run_partial.tmp")
        const writing = path.join(root, "run_writing.tmp")
        yield* Effect.promise(() => writeFile(partial, "partial"))
        yield* Effect.promise(() => writeFile(writing, "being written"))
        yield* Effect.promise(() => writeFile(path.join(root, "notes.txt"), "not a snapshot"))
        const now = Date.now()
        const expired = new Date(now - Duration.toMillis(Duration.days(8)))
        const oldTemporary = new Date(now - Duration.toMillis(Duration.hours(2)))
        yield* Effect.promise(() => utimes(snapshot(root, "run_expired"), expired, expired))
        yield* Effect.promise(() => utimes(partial, oldTemporary, oldTemporary))

        yield* store.sweep({ keep: (runID) => runID !== "run_drop" })

        expect(yield* exists(snapshot(root, "run_keep"))).toBe(true)
        expect(yield* exists(snapshot(root, "run_drop"))).toBe(false)
        expect(yield* exists(snapshot(root, "run_expired"))).toBe(false)
        expect(yield* exists(partial)).toBe(false)
        expect(yield* exists(writing)).toBe(true)
        expect(yield* exists(path.join(root, "notes.txt"))).toBe(true)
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

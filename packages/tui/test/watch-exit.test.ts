import { expect, test } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"
import { closeWatchOnCleanup, safeWatch } from "../src/util/watch"
import { isProcessExiting, markProcessExiting } from "@opencode/util/process-exit"

function spyClose() {
  const dir = mkdtempSync(path.join(tmpdir(), "oc-watch-exit-"))
  const watcher = safeWatch(dir, () => {})
  if (!watcher) throw new Error("fs.watch unavailable")
  let closed = 0
  const close = watcher.close.bind(watcher)
  watcher.close = () => {
    closed++
    close()
  }
  return { watcher, closed: () => closed, cleanup: () => rmSync(dir, { recursive: true, force: true }) }
}

test("cleanup closes fs watchers while the process keeps running", () => {
  expect(isProcessExiting()).toBe(false)
  const spy = spyClose()
  closeWatchOnCleanup(spy.watcher)
  expect(spy.closed()).toBe(1)
  closeWatchOnCleanup(undefined)
  spy.cleanup()
})

test("cleanup leaves fs watchers open once the process is exiting", () => {
  const spy = spyClose()
  markProcessExiting()
  expect(isProcessExiting()).toBe(true)
  closeWatchOnCleanup(spy.watcher)
  expect(spy.closed()).toBe(0)
  spy.watcher.close()
  spy.cleanup()
})

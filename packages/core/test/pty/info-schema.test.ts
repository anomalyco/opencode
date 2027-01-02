import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import { Pty } from "@opencode/core/pty"

const sample = (pid: number) => ({
  id: "pty_01J5Y5H0AH4Q4NXJ6P4C3P5V2K",
  title: "demo",
  command: "cmd.exe",
  args: [],
  cwd: "C:\\",
  status: "running",
  pid,
})

describe("Pty.Info", () => {
  test("accepts pid 0 (Windows ConPTY assigns the pid asynchronously)", () => {
    expect(Schema.decodeUnknownSync(Pty.Info)(sample(0)).pid).toBe(0)
  })

  test("rejects a negative pid", () => {
    expect(() => Schema.decodeUnknownSync(Pty.Info)(sample(-1))).toThrow()
  })

  test.each([-1073741819, -1])("accepts a negative Windows exit code (%d)", (exitCode) => {
    const info = { ...sample(1234), status: "exited", exitCode }
    expect(Schema.encodeSync(Pty.Info)(Schema.decodeUnknownSync(Pty.Info)(info)).exitCode).toBe(exitCode)
    expect(Schema.decodeUnknownSync(Pty.Event.Exited.data)({ id: info.id, exitCode }).exitCode).toBe(exitCode)
  })
})

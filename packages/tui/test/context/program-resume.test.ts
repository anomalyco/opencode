import { afterEach, expect, test } from "bun:test"
import type { ProgramResume } from "@opentui/core"
import path from "node:path"
import { createProgramResume, resumeCommand, withProgramResumeToken } from "../../src/context/program-resume"
import type { Route } from "../../src/context/route"

const token = "dummy-token-replace-me"
const original = process.env.OSC7577_TOKEN

afterEach(() => {
  if (original === undefined) delete process.env.OSC7577_TOKEN
  else process.env.OSC7577_TOKEN = original
})

test("gives the token to the renderer only while it is created", () => {
  delete process.env.OSC7577_TOKEN
  expect(withProgramResumeToken(token, () => process.env.OSC7577_TOKEN)).toBe(token)
  expect(process.env.OSC7577_TOKEN).toBeUndefined()
  expect(() =>
    withProgramResumeToken(token, () => {
      throw new Error("setup failed")
    }),
  ).toThrow("setup failed")
  expect(process.env.OSC7577_TOKEN).toBeUndefined()
  expect(withProgramResumeToken(undefined, () => "OSC7577_TOKEN" in process.env)).toBe(false)
})

// withProgramResumeToken depends on createCliRenderer constructing the renderer, which reads the token, before its
// first await. This runs a real renderer on a child's stdout, so an OpenTUI change there fails here instead of
// silently stopping reports. It also checks that the clear exit() sends just before destroying the renderer is
// written, or a TUI the user quit would come back after the next terminal restart.
test("a renderer created with the token reports a signed command, and the clear on quit is written", async () => {
  const child = Bun.spawn(
    [process.execPath, path.join(import.meta.dir, "../fixture/program-resume-renderer.ts"), token],
    {
      cwd: path.join(import.meta.dir, "../.."),
      env: Object.fromEntries(Object.entries(process.env).filter(([name]) => name !== "OSC7577_TOKEN")),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    },
  )
  const [output, errors, code] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ])
  expect(errors).toBe("")
  expect(code).toBe(0)
  const report = output.match(/\x1b\]7577;(pid=(\d+):time=\d+:argv=([^:]*):cwd=[^:]*):mac=([0-9a-f]{64})\x1b\\/)
  expect(report?.[2]).toBe(String(child.pid))
  expect(report?.[3]?.split(",").map((value) => Buffer.from(value, "base64").toString())).toEqual([
    "opencode",
    "--session",
    "ses_resume",
  ])
  expect(report?.[4]).toBe(new Bun.CryptoHasher("sha256").update(`${report?.[1]}:${token}`).digest("hex"))
  const clear = output.match(/\x1b\]7577;(pid=(\d+):time=\d+:clear=1):mac=([0-9a-f]{64})\x1b\\/)
  expect(clear?.[2]).toBe(String(child.pid))
  expect(clear?.[3]).toBe(new Bun.CryptoHasher("sha256").update(`${clear?.[1]}:${token}`).digest("hex"))
  expect(clear?.index).toBeGreaterThan(report?.index ?? Infinity)
})

// Over every kind of route and start: what is reported names the route and the server it came from and nothing else
// the user started with, and the routes no command reopens keep the last report.
test("a command names its route and nothing to repeat", () => {
  const routes: Array<[Route, boolean]> = [
    [{ type: "home" }, true],
    [{ type: "session", sessionID: "ses_a" }, true],
    [{ type: "session", sessionID: "ses b" }, true],
    [{ type: "session", sessionID: "dummy" }, false],
    [{ type: "plugin", id: "diffs", name: "view" }, false],
  ]
  for (const [route, opens] of routes) {
    for (const standalone of [false, true]) {
      const argv = resumeCommand("cli", standalone, route)
      expect(argv !== undefined).toBe(opens)
      if (argv === undefined) continue
      expect(argv).toEqual([
        "cli",
        ...(route.type === "session" ? ["--session", route.sessionID] : []),
        ...(standalone ? ["--standalone"] : []),
      ])
    }
  }
})

test("reports each new command once, and keeps the last one on a plugin's route", () => {
  const resume = setup()
  resume.report({ type: "home" })
  resume.report({ type: "session", sessionID: "ses_a" })
  resume.report({ type: "session", sessionID: "ses_a" })
  resume.report({ type: "plugin", id: "diffs", name: "view" })
  resume.report({ type: "session", sessionID: "ses_a" })
  resume.report({ type: "home" })
  expect(resume.reports).toEqual([command(), command("ses_a"), command()])
})

test("reports again a command that did not reach the output, or that OpenTUI rejected", () => {
  const resume = setup()
  resume.queue = false
  resume.report({ type: "session", sessionID: "ses_a" })
  resume.queue = true
  resume.report({ type: "session", sessionID: "ses_a" })
  resume.reject = true
  resume.report({ type: "home" })
  resume.reject = false
  resume.report({ type: "home" })
  expect(resume.reports).toEqual([command("ses_a"), command("ses_a"), command()])
  expect(resume.errors).toEqual(["forbidden"])
})

function setup() {
  const state = { queue: true, reject: false, reports: [] as ProgramResume[], errors: [] as unknown[] }
  const report = createProgramResume({
    command: "opencode2-node",
    standalone: false,
    cwd: "/home/user/project",
    renderer: {
      setProgramResume(resume) {
        if (state.reject) throw "forbidden"
        state.reports.push(resume)
        return state.queue
      },
    },
    onError: (error) => state.errors.push(error),
  })
  return Object.assign(state, { report })
}

function command(sessionID?: string) {
  return {
    argv: ["opencode2-node", ...(sessionID ? ["--session", sessionID] : [])],
    cwd: "/home/user/project",
  }
}

/**
 * Tear model A (full_codemode OFF): drives real OpenCode core services across planned handoff and
 * crash restarts with full_codemode disabled, verifying that nothing from durable Code Mode leaks
 * when the flag is off.
 */
import fs from "node:fs/promises"
import path from "node:path"
import { assert, choice, expect, host, test, type Choice } from "@anomaly/tear/mbt"
import { CodeModeSnapshotFile } from "@opencode/core/codemode/snapshot-file"
import type { Session } from "@opencode/core/session"
import { RestartWorld, type WorldObservation } from "./codemode-restart-world"

export const BUG_FLAG_OFF = "flag-off-writes-snapshot"

export type ScriptKind = "shell" | "fetch" | "tool"

export type Action =
  | { readonly op: "startScript"; readonly slot: 0 | 1; readonly kind: ScriptKind }
  | { readonly op: "startDirectShell"; readonly slot: 0 | 1; readonly background: boolean }
  | { readonly op: "finishScript"; readonly tag: string }
  | { readonly op: "finishDirectShell"; readonly tag: string }
  | { readonly op: "userCancel"; readonly slot: 0 | 1 }
  | { readonly op: "handoffRestart" }
  | { readonly op: "crashRestart" }

interface TrackedScript {
  tag: string
  slot: 0 | 1
  sessionID: string
  callID: string
  kind: ScriptKind
  expectedText: string
  resolved: boolean
  outcome: "running" | "completed" | "interrupted" | "rejected-shell"
}

interface TrackedDirectShell {
  tag: string
  slot: 0 | 1
  sessionID: string
  callID: string
  background: boolean
  daemonID: number
  initialPid: number | null
  exited: boolean
  survivedHandoff: boolean
  lostOnCrash: boolean
  cancelled: boolean
}

export interface ModelState {
  sessions: [string, string]
  scripts: TrackedScript[]
  shells: TrackedDirectShell[]
}

interface HostApp {
  readonly world: RestartWorld
  readonly bug: boolean
  sessions: [Session.ID, Session.ID]
  obs: WorldObservation
  flagOk: boolean
  directShellOk: boolean
  seq: number
}

type Reply =
  | { readonly op: "boot"; readonly sessions: [string, string] }
  | {
      readonly op: "startedScript"
      readonly tag: string
      readonly sessionID: string
      readonly callID: string
      readonly expectedText: string
    }
  | {
      readonly op: "startedDirectShell"
      readonly tag: string
      readonly sessionID: string
      readonly callID: string
      readonly daemonID: number
      readonly pid: number | null
    }
  | { readonly op: "finishedScript" }
  | { readonly op: "finishedDirectShell" }
  | { readonly op: "cancelled" }
  | { readonly op: "restarted"; readonly hadFullRuns: boolean }

async function refreshApp(app: HostApp) {
  const flag = await app.world.checkLocationFlag(app.world.dirOff)
  app.flagOk = flag.enabled === false
  app.directShellOk = flag.directShell === true
  app.obs = await app.world.settle(app.sessions)
}

export const flagOffHost = host<HostApp, Action, Reply, WorldObservation>({
  async open(ctx) {
    const world = await RestartWorld.create({ dataDir: ctx.dataDir, flagMode: "off" })
    const s0 = await world.createSession("off")
    const s1 = await world.createSession("off")
    const flag = await world.checkLocationFlag(world.dirOff)
    const obs = await world.settle([s0, s1])
    return {
      world,
      bug: ctx.bug === BUG_FLAG_OFF,
      sessions: [s0, s1],
      obs,
      flagOk: flag.enabled === false,
      directShellOk: flag.directShell === true,
      seq: 0,
    }
  },

  async act(app, action): Promise<Reply> {
    switch (action.op) {
      case "startScript": {
        const tag = `off_s${++app.seq}`
        const callID = `call_${tag}`
        const sessionID = app.sessions[action.slot]
        const code =
          action.kind === "shell"
            ? `return await tools.shell({ command: "echo ${tag}" })`
            : action.kind === "fetch"
              ? `const r = await fetch("${app.world.http.baseUrl}/get/${tag}"); return await r.text()`
              : `return await tools.cm_idempotent({ tag: "${tag}" })`
        const expectedText = action.kind === "shell" ? "" : action.kind === "fetch" ? `get-${tag}-ok` : `idem-${tag}-ok`
        const directive = app.world.enqueueDirective("execute", callID, { code })
        await app.world.promptDirective(sessionID, directive)
        if (action.kind === "shell") {
          await app.world.waitUntil(async () => {
            const s = await app.world.readSession(sessionID)
            return !s.active && s.parts.some((p) => p.id === callID && p.status !== "running")
          }, `rejected shell script ${tag}`)
        }
        if (action.kind === "fetch") {
          await app.world.waitUntil(() => app.world.http.getCount(tag) >= 1, `script ${tag} fetch`)
        }
        if (action.kind === "tool") {
          await app.world.waitUntil(() => (app.world.edges.idempotent.get(tag)?.count ?? 0) >= 1, `script ${tag} tool`)
        }
        return { op: "startedScript", tag, sessionID, callID, expectedText }
      }

      case "startDirectShell": {
        const tag = `off_sh${++app.seq}`
        const callID = `call_${tag}`
        const sessionID = app.sessions[action.slot]
        const beforeIDs = new Set(app.world.daemon.processes.map((p) => p.id))
        const directive = app.world.enqueueDirective("shell", callID, {
          command: `echo ${tag}`,
          ...(action.background ? { background: true } : {}),
        })
        await app.world.promptDirective(sessionID, directive)
        let createdID = -1
        let createdPid: number | null = null
        await app.world.waitUntil(() => {
          const found = app.world.daemon.processes.find((p) => p.mode === "pipe" && !beforeIDs.has(p.id))
          if (!found) return false
          createdID = found.id
          createdPid = found.pid
          return true
        }, `direct shell ${tag}`)
        if (action.background) {
          await app.world.waitUntil(async () => {
            const s = await app.world.readSession(sessionID)
            return !s.active && s.parts.some((p) => p.id === callID && p.status === "completed")
          }, `background direct shell ${tag} return`)
        }
        return { op: "startedDirectShell", tag, sessionID, callID, daemonID: createdID, pid: createdPid }
      }

      case "finishScript": {
        app.world.edges.resolvePlain(action.tag)
        app.world.edges.resolveIdempotent(action.tag)
        app.world.http.resolveGet(action.tag)
        return { op: "finishedScript" }
      }

      case "finishDirectShell": {
        const num = app.world.daemon.processes.find(
          (p) => p.mode === "pipe" && p.command.join(" ").includes(action.tag),
        )?.id
        if (num !== undefined) app.world.exitDaemonShell(num, 0)
        return { op: "finishedDirectShell" }
      }

      case "userCancel": {
        await app.world.interruptSession(app.sessions[action.slot])
        return { op: "cancelled" }
      }

      case "handoffRestart": {
        const { hadFullRuns } = await app.world.beginPlannedHandoff(true)
        if (app.bug) {
          const snapDir = path.join(app.world.cacheDir, CodeModeSnapshotFile.DIRECTORY)
          await fs.mkdir(snapDir, { recursive: true })
          await fs.writeFile(path.join(snapDir, "cm_planted_leak.snapshot"), "leaked")
        }
        await app.world.closeCurrentServer()
        await app.world.bootServer({
          version: app.world.version,
          flags: "-full_codemode",
          withDaemon: true,
          recover: true,
        })
        return { op: "restarted", hadFullRuns }
      }

      case "crashRestart": {
        await app.world.crashAndReboot({ flags: "-full_codemode", killDaemonProcesses: true })
        return { op: "restarted", hadFullRuns: false }
      }
    }
  },

  async settle(app) {
    await refreshApp(app)
  },

  observe: (app) => app.obs,

  close: (app) => app.world.close(),
})

export default test<Action, ModelState, { app: typeof flagOffHost }>({
  id: "codemode-restart-flag-off",
  description: "Code Mode and direct shells across handoff and crash restarts with full_codemode off",
  maxSteps: 16,
  bug: BUG_FLAG_OFF,
  hosts: { app: flagOffHost },

  state: (): ModelState => ({
    sessions: ["", ""],
    scripts: [],
    shells: [],
  }),

  choices(w) {
    const app = w.apps.app
    const obs = app.obs
    const out: Choice<Action>[] = []
    const s0 = obs.sessions[app.sessions[0]]
    const s1 = obs.sessions[app.sessions[1]]

    if (w.state.scripts.length < 6) {
      for (const [slot, sess] of [
        [0, s0],
        [1, s1],
      ] as const) {
        if (sess && !sess.active) {
          out.push(choice<Action>({ op: "startScript", slot, kind: "shell" }, 3))
          out.push(choice<Action>({ op: "startScript", slot, kind: "fetch" }, 3))
          out.push(choice<Action>({ op: "startScript", slot, kind: "tool" }, 3))
        }
      }
    }

    if (w.state.shells.length < 4) {
      for (const [slot, sess] of [
        [0, s0],
        [1, s1],
      ] as const) {
        if (sess && !sess.active) {
          out.push(choice<Action>({ op: "startDirectShell", slot, background: false }, 2))
          out.push(choice<Action>({ op: "startDirectShell", slot, background: true }, 2))
        }
      }
    }

    for (const script of w.state.scripts) {
      if (script.outcome === "running" && !script.resolved) {
        out.push(choice<Action>({ op: "finishScript", tag: script.tag }, 4))
      }
    }

    for (const sh of w.state.shells) {
      if (!sh.exited && !sh.cancelled && !sh.lostOnCrash) {
        out.push(choice<Action>({ op: "finishDirectShell", tag: sh.tag }, 4))
      }
    }

    if (s0?.active) out.push(choice<Action>({ op: "userCancel", slot: 0 }, 2))
    if (s1?.active) out.push(choice<Action>({ op: "userCancel", slot: 1 }, 2))

    if (w.state.scripts.length > 0 || w.state.shells.length > 0) {
      out.push(choice<Action>({ op: "handoffRestart" }, 3))
      out.push(choice<Action>({ op: "crashRestart" }, 2))
    }

    return out
  },

  act(w, action) {
    w.hosts.app.send(action)
  },

  reply(w, sent, rawReply) {
    const action = sent.action
    const reply = rawReply as Reply
    w.state.sessions = [w.apps.app.sessions[0], w.apps.app.sessions[1]]

    if (reply.op === "startedScript" && action.op === "startScript") {
      w.state.scripts.push({
        tag: reply.tag,
        slot: action.slot,
        sessionID: reply.sessionID,
        callID: reply.callID,
        kind: action.kind,
        expectedText: reply.expectedText,
        resolved: action.kind === "shell",
        outcome: action.kind === "shell" ? "rejected-shell" : "running",
      })
      return
    }

    if (reply.op === "startedDirectShell" && action.op === "startDirectShell") {
      w.state.shells.push({
        tag: reply.tag,
        slot: action.slot,
        sessionID: reply.sessionID,
        callID: reply.callID,
        background: action.background,
        daemonID: reply.daemonID,
        initialPid: reply.pid,
        exited: false,
        survivedHandoff: false,
        lostOnCrash: false,
        cancelled: false,
      })
      return
    }

    if (action.op === "finishScript") {
      const script = w.state.scripts.find((s) => s.tag === action.tag)
      if (script && script.outcome === "running") {
        script.resolved = true
        script.outcome = "completed"
      }
      return
    }

    if (action.op === "finishDirectShell") {
      const sh = w.state.shells.find((s) => s.tag === action.tag)
      if (sh) sh.exited = true
      return
    }

    if (action.op === "userCancel") {
      for (const script of w.state.scripts) {
        if (script.slot === action.slot && script.outcome === "running") {
          script.outcome = "interrupted"
        }
      }
      for (const sh of w.state.shells) {
        if (sh.slot === action.slot && !sh.background && !sh.survivedHandoff && !sh.exited) {
          sh.cancelled = true
        }
      }
      return
    }

    if (action.op === "handoffRestart" && reply.op === "restarted") {
      assert(!reply.hadFullRuns, "flag-off-no-full-runs", "handoff prepared full Code Mode runs with flag off")
      for (const script of w.state.scripts) {
        if (script.outcome === "running") script.outcome = "interrupted"
      }
      for (const sh of w.state.shells) {
        if (!sh.exited && !sh.cancelled && !sh.lostOnCrash) sh.survivedHandoff = true
      }
      return
    }

    if (action.op === "crashRestart") {
      for (const script of w.state.scripts) {
        if (script.outcome === "running") script.outcome = "interrupted"
      }
      for (const sh of w.state.shells) {
        if (!sh.exited && !sh.cancelled) sh.lostOnCrash = true
      }
    }
  },

  check(w) {
    const app = w.apps.app
    const obs = w.snapshots.app

    assert(app.flagOk, "flag-stays-off", "full_codemode became enabled in flag-off model")
    assert(app.directShellOk, "direct-shell-exposed", "direct shell tool missing when full_codemode is off")
    expect(obs.snapshotFiles, "no-snapshot-files").toEqual([])
    expect(obs.tmpFiles, "no-snapshot-tmp-files").toEqual([])
    expect(obs.codemodeJobs, "no-codemode-jobs").toEqual([])

    for (const session of Object.values(obs.sessions)) {
      for (const notice of session.notices) {
        assert(notice.source !== "codemode", "no-codemode-notices", `unexpected codemode notice ${notice.id}`)
      }
      for (const part of session.parts) {
        if (part.name === "execute") {
          assert(!part.hasData, "no-saved-execute-data", `execute part ${part.id} saved durable data with flag off`)
          assert(part.jobID === undefined, "no-execute-job-id", `execute part ${part.id} attached a codemode jobID`)
        }
      }
    }

    for (const ds of obs.daemonShells) {
      assert(!ds.retain, "direct-shells-never-retained", `daemon shell ${ds.id} set retain: true with flag off`)
    }

    for (const script of w.state.scripts) {
      const count =
        script.kind === "shell"
          ? (app.world.edges.plain.get(script.tag)?.count ?? 0)
          : script.kind === "fetch"
            ? app.world.http.getCount(script.tag)
            : (app.world.edges.idempotent.get(script.tag)?.count ?? 0)
      assert(count <= 1, "no-resumed-scripts", `script ${script.tag} ran inner call ${count} times with flag off`)

      const part = obs.sessions[script.sessionID]?.parts.find((p) => p.id === script.callID)
      assert(part !== undefined, "script-part-recorded", `missing execute part ${script.callID}`)
      if (script.outcome === "running") {
        expect(part?.status, "running-script-status").toEqual("running")
      }
      if (script.outcome === "completed") {
        expect(part?.status, "completed-script-status").toEqual("completed")
        assert(
          (part?.text ?? "").includes(script.expectedText),
          "completed-script-output",
          `script ${script.tag} output mismatch: ${part?.text}`,
        )
      }
      if (script.outcome === "rejected-shell") {
        assert(
          (part?.text ?? "").includes("shell"),
          "codemode-shell-rejected-when-flag-off",
          `expected tools.shell rejection with flag off, got: ${part?.text}`,
        )
        assert(
          !obs.daemonShells.some((d) => d.command.includes(script.tag)),
          "codemode-shell-not-spawned-when-flag-off",
          `tools.shell spawned a daemon process with flag off: ${script.tag}`,
        )
      }
      if (script.outcome === "interrupted") {
        expect(part?.status, "interrupted-script-status").toEqual("error")
        assert(
          !(part?.text ?? "").includes("still running"),
          "interrupted-script-not-backgrounded",
          `script ${script.tag} moved to background with flag off`,
        )
      }
    }

    for (const sh of w.state.shells) {
      const ds = obs.daemonShells.find((d) => d.id === sh.daemonID)
      assert(ds !== undefined, "direct-shell-daemon-entry", `missing daemon shell ${sh.daemonID}`)
      expect(ds?.pid, "direct-shell-keeps-pid").toEqual(sh.initialPid)
      if (sh.survivedHandoff && !sh.exited && !sh.lostOnCrash) {
        expect(ds?.status, "direct-shell-survives-handoff").toEqual("running")
      }
      if (sh.exited && (sh.background || sh.survivedHandoff) && !sh.lostOnCrash && !sh.cancelled) {
        const notices = obs.sessions[sh.sessionID]?.notices.filter((n) => n.source === "shell") ?? []
        assert(notices.length >= 1, "direct-shell-delivers-notice", `direct shell ${sh.tag} missing shell notice`)
      }
    }
  },
})

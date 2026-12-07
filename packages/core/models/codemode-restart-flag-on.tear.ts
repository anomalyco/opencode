/**
 * Tear model B (full_codemode ON): drives real OpenCode core services across foreground and
 * background Code Mode scripts (shell, GET, POST, agent(), idempotent tools), calls finishing,
 * user cancellation, planned handoffs (with and without daemon ticket), failed handoff + /shutdown,
 * SIGKILL crashes, same-version relaunches, version-mismatch relaunches, second handoffs during
 * resume, new scripts during a handoff, session deletion, hourly snapshot sweeps, and concurrent
 * flag-off sessions on the same server. Scripts that hold, drop or read a fetch response while they wait
 * check that a suspend is refused exactly when the saved state would still reach a live, unread body.
 */
import { assert, choice, expect, host, test, type Choice } from "@anomaly/tear/mbt"
import type { Session } from "@opencode/core/session"
import { RestartWorld, type WorldObservation } from "./codemode-restart-world"

export const BUG_FLAG_ON = "duplicate-terminal-notice"
/** A handoff that refuses a script which dropped its fetch response, as the collector-based check sometimes did. */
export const BUG_DROPPED_RESPONSE = "dropped-response-blocks-suspend"

export type InnerKind =
  | "shell"
  | "get"
  | "post"
  | "agent"
  | "idempotent"
  | "held-response"
  | "dropped-response"
  | "read-response"
  | "drained-response"

/**
 * Kinds that fetch a response at once and then wait on `cm_idempotent`: holding it, having dropped it, having read it,
 * or still holding a reader that read the body to its end.
 */
const responseKinds: ReadonlySet<string> = new Set([
  "held-response",
  "dropped-response",
  "read-response",
  "drained-response",
])

export type Action =
  | { readonly op: "startScript"; readonly slot: 0 | 1; readonly background: boolean; readonly kind: InnerKind }
  | { readonly op: "startFlagOffScript" }
  | { readonly op: "startFlagOffDirectShell" }
  | { readonly op: "finishCall"; readonly tag: string }
  | { readonly op: "userCancelSession"; readonly slot: 0 | 1 }
  | { readonly op: "userCancelJob"; readonly runID: string }
  | { readonly op: "plannedHandoff"; readonly withDaemon: boolean }
  | { readonly op: "newScriptDuringHandoff"; readonly background: boolean }
  | { readonly op: "handoffFailureShutdown" }
  | { readonly op: "relaunch" }
  | { readonly op: "versionMismatchRelaunch" }
  | { readonly op: "secondHandoffDuringResume"; readonly withDaemon: boolean }
  | { readonly op: "crash" }
  | { readonly op: "deleteSession"; readonly slot: 0 | 1 }
  | { readonly op: "sweep" }

type ScriptPhase = "live-fg" | "live-bg" | "handoff-saved" | "handoff-unsaved" | "resumed-bg" | "done"

type ExpectedOutcome =
  | "pending"
  | "completed-fg"
  | "completed-notice"
  | "interrupted-fg"
  | "interrupted-notice"
  | "cancelled-notice"
  | "refused-restarting"

export interface TrackedScript {
  tag: string
  slot: 0 | 1
  sessionID: string
  callID: string
  runID: string
  background: boolean
  kind: InnerKind | "during-handoff"
  expectedText: string
  shellDaemonID?: number
  shellInitialPid?: number | null
  resolved: boolean
  restartsWhileInFlight: number
  phase: ScriptPhase
  outcome: ExpectedOutcome
  sessionDeleted: boolean
  startedDuringHandoff: boolean
  hitFailedHandoff: boolean
}

export interface TrackedFlagOff {
  tag: string
  callID: string
  kind: "script" | "shell"
  daemonID?: number
  resolved: boolean
}

export interface ModelState {
  versionNum: number
  handingOff: boolean
  sweptAfterUnreferenced: boolean
  needsSweep: boolean
  onSessions: [string, string]
  offSession: string
  scripts: TrackedScript[]
  flagOffItems: TrackedFlagOff[]
}

interface HostApp {
  readonly world: RestartWorld
  readonly bug: boolean
  readonly bugDroppedResponse: boolean
  /** Run IDs of the scripts that dropped their fetch response. */
  readonly droppedResponseRuns: Set<string>
  onSessions: [Session.ID, Session.ID]
  allTrackedSessions: Session.ID[]
  offSession: Session.ID
  tempHandoffSession: Session.ID
  obs: WorldObservation
  flagOnOk: boolean
  flagOffOk: boolean
  seq: number
}

type Reply =
  | {
      readonly op: "startedScript"
      readonly tag: string
      readonly sessionID: string
      readonly callID: string
      readonly runID: string
      readonly expectedText: string
      readonly shellDaemonID?: number
      readonly shellInitialPid?: number | null
    }
  | { readonly op: "startedFlagOff"; readonly tag: string; readonly callID: string; readonly daemonID?: number }
  | { readonly op: "finishedCall" }
  | { readonly op: "cancelled" }
  | {
      readonly op: "handoffPrepared"
      readonly unresolvedStayedOpen: boolean
      readonly savedSnapshots: readonly string[]
    }
  | {
      readonly op: "refusedDuringHandoff"
      readonly tag: string
      readonly sessionID: string
      readonly callID: string
      readonly status: string
      readonly text: string
    }
  | { readonly op: "failedHandoffShutdown" }
  | { readonly op: "relaunched"; readonly version: string }
  | { readonly op: "secondHandoffDone"; readonly unresolvedStayedOpen: boolean }
  | { readonly op: "crashed" }
  | { readonly op: "deletedSession"; readonly deletedID: string; readonly replacementID: string }
  | { readonly op: "swept" }

// A POST in flight can't be sent again, and a held response's body can't be saved.
const isSaveable = (kind: InnerKind) => kind !== "post" && kind !== "held-response"

async function refreshApp(app: HostApp) {
  const onCheck = await app.world.checkLocationFlag(app.world.dirOn)
  const offCheck = await app.world.checkLocationFlag(app.world.dirOff)
  app.flagOnOk = onCheck.enabled === true && onCheck.directShell === false
  app.flagOffOk = offCheck.enabled === false && offCheck.directShell === true
  app.obs = await app.world.settle(app.allTrackedSessions)
}

function isCallStillOpen(app: HostApp, script: TrackedScript) {
  if (script.resolved) return false
  if (script.kind === "shell") {
    const p = app.world.daemon.processes.find((item) => item.id === script.shellDaemonID)
    return p?.lifecycle.status === "running"
  }
  if (script.kind === "get") return !(app.world.http.gets.get(script.tag)?.resolved ?? false)
  if (script.kind === "post") return !(app.world.http.posts.get(script.tag)?.resolved ?? false)
  if (script.kind === "agent") return !(app.world.edges.agents.get(script.tag)?.resolved ?? false)
  if (script.kind === "idempotent" || responseKinds.has(script.kind))
    return !(app.world.edges.idempotent.get(script.tag)?.resolved ?? false)
  return false
}

export const flagOnHost = host<HostApp, Action, Reply, WorldObservation>({
  async open(ctx) {
    const world = await RestartWorld.create({ dataDir: ctx.dataDir, flagMode: "mixed" })
    const s0 = await world.createSession("on")
    const s1 = await world.createSession("on")
    const tempHandoffSession = await world.createSession("on")
    const offSession = await world.createSession("off")
    const allTrackedSessions = [s0, s1, tempHandoffSession, offSession]
    const onCheck = await world.checkLocationFlag(world.dirOn)
    const offCheck = await world.checkLocationFlag(world.dirOff)
    const obs = await world.settle(allTrackedSessions)
    return {
      world,
      bug: ctx.bug === BUG_FLAG_ON,
      bugDroppedResponse: ctx.bug === BUG_DROPPED_RESPONSE,
      droppedResponseRuns: new Set(),
      onSessions: [s0, s1],
      offSession,
      tempHandoffSession,
      allTrackedSessions,
      obs,
      flagOnOk: onCheck.enabled === true && onCheck.directShell === false,
      flagOffOk: offCheck.enabled === false && offCheck.directShell === true,
      seq: 0,
    }
  },

  async act(app, action): Promise<Reply> {
    switch (action.op) {
      case "startScript": {
        const tag = `s${++app.seq}`
        const callID = `call_${tag}`
        const sessionID = app.onSessions[action.slot]
        const beforeDaemon = new Set(app.world.daemon.processes.map((p) => p.id))
        const body = `fetch("${app.world.http.baseUrl}/body/${tag}")`
        const wait = `tools.cm_idempotent({ tag: "${tag}" })`
        const code =
          action.kind === "held-response"
            ? `const r = await ${body}; const v = await ${wait}; return [await r.text(), v]`
            : action.kind === "dropped-response"
              ? `await ${body}; return await ${wait}`
              : action.kind === "read-response"
                ? `const t = await (await ${body}).text(); return [t, await ${wait}]`
                : action.kind === "drained-response"
                  ? `const reader = (await ${body}).body.getReader(); while (!(await reader.read()).done) {} return [typeof reader.read, await ${wait}]`
                  : action.kind === "shell"
                    ? `const r = await tools.shell({ command: "echo ${tag}" }); return "sh-" + "${tag}" + "-" + String(r.exitCode)`
                    : action.kind === "get"
                      ? `const r = await fetch("${app.world.http.baseUrl}/get/${tag}"); return await r.text()`
                      : action.kind === "post"
                        ? `const r = await fetch("${app.world.http.baseUrl}/post/${tag}", { method: "POST", body: "${tag}" }); return await r.text()`
                        : action.kind === "agent"
                          ? `return await agent("AGENT_TASK:${tag}", { agent: "general" })`
                          : `return await tools.cm_idempotent({ tag: "${tag}" })`
        const expectedText =
          action.kind === "shell"
            ? `sh-${tag}-0`
            : action.kind === "get"
              ? `get-${tag}-ok`
              : action.kind === "post"
                ? `post-${tag}-ok`
                : action.kind === "agent"
                  ? `agent-${tag}-ok`
                  : `idem-${tag}-ok`

        const directive = app.world.enqueueDirective("execute", callID, {
          code,
          ...(action.background ? { background: true } : {}),
        })
        await app.world.promptDirective(sessionID, directive)

        let shellDaemonID: number | undefined
        let shellInitialPid: number | null | undefined
        await app.world.waitUntil(() => {
          if (action.kind === "shell") {
            const found = app.world.daemon.processes.find((p) => p.mode === "pipe" && !beforeDaemon.has(p.id))
            if (!found) return false
            shellDaemonID = found.id
            shellInitialPid = found.pid
            return true
          }
          if (action.kind === "get") return app.world.http.getCount(tag) >= 1
          if (action.kind === "post") return app.world.http.postCount(tag) >= 1
          if (action.kind === "agent") return (app.world.edges.agents.get(tag)?.waiters.size ?? 0) >= 1
          return (app.world.edges.idempotent.get(tag)?.waiters.size ?? 0) >= 1
        }, `script ${tag} inner ${action.kind}`)

        let runID = ""
        await app.world.waitUntil(async () => {
          const s = await app.world.readSession(sessionID)
          const part = s.parts.find((p) => p.id === callID)
          const foundRun = action.background ? part?.jobID : part?.runID
          if (!foundRun) return false
          runID = foundRun
          return action.background ? !s.active : true
        }, `script ${tag} runID`)
        if (action.kind === "dropped-response") app.droppedResponseRuns.add(runID)

        return {
          op: "startedScript",
          tag,
          sessionID,
          callID,
          runID,
          expectedText,
          ...(shellDaemonID !== undefined ? { shellDaemonID, shellInitialPid } : {}),
        }
      }

      case "startFlagOffScript": {
        const tag = `fo_s${++app.seq}`
        const callID = `call_${tag}`
        const code = `const r = await fetch("${app.world.http.baseUrl}/get/${tag}"); return await r.text()`
        const directive = app.world.enqueueDirective("execute", callID, { code })
        await app.world.promptDirective(app.offSession, directive)
        await app.world.waitUntil(() => app.world.http.getCount(tag) >= 1, `flag-off script ${tag}`)
        return { op: "startedFlagOff", tag, callID }
      }

      case "startFlagOffDirectShell": {
        const tag = `fo_sh${++app.seq}`
        const callID = `call_${tag}`
        const beforeDaemon = new Set(app.world.daemon.processes.map((p) => p.id))
        const directive = app.world.enqueueDirective("shell", callID, { command: `echo ${tag}`, background: true })
        await app.world.promptDirective(app.offSession, directive)
        let daemonID: number | undefined
        await app.world.waitUntil(() => {
          const found = app.world.daemon.processes.find((p) => p.mode === "pipe" && !beforeDaemon.has(p.id))
          if (!found) return false
          daemonID = found.id
          return true
        }, `flag-off shell ${tag}`)
        return { op: "startedFlagOff", tag, callID, daemonID }
      }

      case "finishCall": {
        const shellProc = app.world.daemon.processes.find(
          (p) => p.mode === "pipe" && p.lifecycle.status === "running" && p.command.join(" ").includes(action.tag),
        )
        if (shellProc) app.world.exitDaemonShell(shellProc.id, 0)
        if (app.world.http.gets.has(action.tag)) app.world.http.resolveGet(action.tag)
        if (app.world.http.posts.has(action.tag)) app.world.http.resolvePost(action.tag)
        if (app.world.edges.agents.has(action.tag)) app.world.edges.resolveAgent(action.tag)
        if (app.world.edges.idempotent.has(action.tag)) app.world.edges.resolveIdempotent(action.tag)
        return { op: "finishedCall" }
      }

      case "userCancelSession": {
        const sessionID = app.onSessions[action.slot]
        await app.world.interruptSession(sessionID)
        await app.world.waitUntil(async () => {
          const read = await app.world.readSession(sessionID)
          if (read.active) return false
          const sessionShellStillRunning = app.world.daemon.processes.some(
            (p) =>
              p.mode === "pipe" &&
              p.lifecycle.status === "running" &&
              p.pipe?.metadata?.sessionID === sessionID &&
              read.parts.some((part) => part.id === p.pipe?.metadata?.callID && part.status === "error"),
          )
          return !sessionShellStillRunning
        }, "session interrupt")
        return { op: "cancelled" }
      }

      case "userCancelJob": {
        await app.world.cancelJob(action.runID)
        return { op: "cancelled" }
      }

      case "plannedHandoff": {
        const runningDaemonBefore = app.world.daemon.processes
          .filter((p) => p.lifecycle.status === "running")
          .map((p) => p.id)
        await app.world.beginPlannedHandoff(action.withDaemon)
        if (app.bugDroppedResponse) for (const runID of app.droppedResponseRuns) await app.world.removeSnapshot(runID)
        const unresolvedStayedOpen = runningDaemonBefore.every(
          (id) => app.world.daemon.processes.find((p) => p.id === id)?.lifecycle.status === "running",
        )
        const obs = await app.world.observe(app.allTrackedSessions)
        return { op: "handoffPrepared", unresolvedStayedOpen, savedSnapshots: obs.snapshotFiles }
      }

      case "newScriptDuringHandoff": {
        const tag = `dh${++app.seq}`
        const callID = `call_${tag}`
        const s = await app.world.readSession(app.tempHandoffSession)
        const targetSession = s.active ? await app.world.createSession("on") : app.tempHandoffSession
        if (!app.allTrackedSessions.includes(targetSession)) app.allTrackedSessions.push(targetSession)
        const directive = app.world.enqueueDirective("execute", callID, {
          code: "return 'during-handoff'",
          ...(action.background ? { background: true } : {}),
        })
        await app.world.promptDirective(targetSession, directive)
        let status = ""
        let text = ""
        await app.world.waitUntil(async () => {
          const read = await app.world.readSession(targetSession)
          const part = read.parts.find((p) => p.id === callID)
          if (!part || part.status === "running" || read.active) return false
          status = part.status
          text = part.text
          return true
        }, `during-handoff script ${tag}`)
        return { op: "refusedDuringHandoff", tag, sessionID: targetSession, callID, status, text }
      }

      case "handoffFailureShutdown": {
        await app.world.failHandoffAndShutdown(app.world.handingOff)
        return { op: "failedHandoffShutdown" }
      }

      case "relaunch": {
        const version = app.world.version
        await app.world.closeCurrentServer()
        await app.world.bootServer({
          version,
          flags: undefined,
          withDaemon: true,
          recover: true,
        })
        if (app.bug) {
          const obs = await app.world.observe(app.allTrackedSessions)
          const resumedJob = obs.codemodeJobs[0]
          if (resumedJob) {
            await app.world.injectDuplicateCodemodeNotice(resumedJob.sessionID as Session.ID, resumedJob.id, "dup-1")
            await app.world.injectDuplicateCodemodeNotice(resumedJob.sessionID as Session.ID, resumedJob.id, "dup-2")
          }
        }
        return { op: "relaunched", version }
      }

      case "versionMismatchRelaunch": {
        const nextNum = Number(app.world.version.slice(1)) + 1
        const version = `v${nextNum}`
        await app.world.closeCurrentServer()
        await app.world.bootServer({
          version,
          flags: undefined,
          withDaemon: true,
          recover: true,
        })
        return { op: "relaunched", version }
      }

      case "secondHandoffDuringResume": {
        const runningDaemonBefore = app.world.daemon.processes
          .filter((p) => p.lifecycle.status === "running")
          .map((p) => p.id)
        await app.world.beginPlannedHandoff(action.withDaemon)
        const unresolvedStayedOpen = runningDaemonBefore.every(
          (id) => app.world.daemon.processes.find((p) => p.id === id)?.lifecycle.status === "running",
        )
        const version = app.world.version
        await app.world.closeCurrentServer()
        await app.world.bootServer({
          version,
          flags: undefined,
          withDaemon: true,
          recover: true,
        })
        return { op: "secondHandoffDone", unresolvedStayedOpen }
      }

      case "crash": {
        await app.world.crashAndReboot({ flags: undefined })
        return { op: "crashed" }
      }

      case "deleteSession": {
        const deletedID = app.onSessions[action.slot]
        await app.world.removeSession(deletedID)
        const replacementID = await app.world.createSession("on")
        app.onSessions[action.slot] = replacementID
        app.allTrackedSessions.push(replacementID)
        return { op: "deletedSession", deletedID, replacementID }
      }

      case "sweep": {
        await app.world.runSweep()
        return { op: "swept" }
      }
    }
  },

  async settle(app) {
    await refreshApp(app)
  },

  observe: (app) => app.obs,

  close: (app) => app.world.close(),
})

export default test<Action, ModelState, { app: typeof flagOnHost }>({
  id: "codemode-restart-flag-on",
  description: "Durable Code Mode scripts across planned handoffs, crashes, failures, sweeps and resumes",
  maxSteps: 18,
  bug: BUG_FLAG_ON,
  hosts: { app: flagOnHost },

  state: (): ModelState => ({
    versionNum: 1,
    handingOff: false,
    sweptAfterUnreferenced: true,
    needsSweep: false,
    onSessions: ["", ""],
    offSession: "",
    scripts: [],
    flagOffItems: [],
  }),

  choices(w) {
    const app = w.apps.app
    const obs = app.obs
    const out: Choice<Action>[] = []

    // While a planned handoff is in progress on the old server, test actions valid during handoff:
    // attempting to start a new script, completing relaunch (same or new version), or failing + /shutdown.
    if (w.state.handingOff) {
      if (w.state.scripts.filter((s) => s.startedDuringHandoff).length < 2) {
        out.push(choice<Action>({ op: "newScriptDuringHandoff", background: false }, 3))
        out.push(choice<Action>({ op: "newScriptDuringHandoff", background: true }, 3))
      }
      if (w.state.scripts.some((s) => s.sessionID === app.onSessions[0] && !s.sessionDeleted)) {
        out.push(choice<Action>({ op: "deleteSession", slot: 0 }, 1))
      }
      if (w.state.scripts.some((s) => s.sessionID === app.onSessions[1] && !s.sessionDeleted)) {
        out.push(choice<Action>({ op: "deleteSession", slot: 1 }, 1))
      }
      out.push(choice<Action>({ op: "relaunch" }, 6))
      out.push(choice<Action>({ op: "versionMismatchRelaunch" }, 2))
      out.push(choice<Action>({ op: "handoffFailureShutdown" }, 2))
      return out
    }

    const s0 = obs.sessions[app.onSessions[0]]
    const s1 = obs.sessions[app.onSessions[1]]
    const sOff = obs.sessions[app.offSession]

    if (w.state.scripts.filter((s) => !s.startedDuringHandoff).length < 6) {
      for (const [slot, sess] of [
        [0, s0],
        [1, s1],
      ] as const) {
        if (sess && sess.exists && !sess.active) {
          for (const background of [false, true]) {
            for (const kind of [
              "shell",
              "get",
              "post",
              "agent",
              "idempotent",
              "held-response",
              "dropped-response",
              "read-response",
              "drained-response",
            ] as const) {
              out.push(choice<Action>({ op: "startScript", slot, background, kind }, 2))
            }
          }
        }
      }
    }

    if (w.state.flagOffItems.length < 2 && sOff && !sOff.active) {
      out.push(choice<Action>({ op: "startFlagOffScript" }, 1))
      out.push(choice<Action>({ op: "startFlagOffDirectShell" }, 1))
    }

    for (const script of w.state.scripts) {
      if (
        (script.phase === "live-fg" || script.phase === "live-bg" || script.phase === "resumed-bg") &&
        isCallStillOpen(app, script)
      ) {
        out.push(choice<Action>({ op: "finishCall", tag: script.tag }, 5))
      }
    }

    for (const fo of w.state.flagOffItems) {
      if (!fo.resolved) {
        out.push(choice<Action>({ op: "finishCall", tag: fo.tag }, 2))
      }
    }

    if (s0?.active) out.push(choice<Action>({ op: "userCancelSession", slot: 0 }, 2))
    if (s1?.active) out.push(choice<Action>({ op: "userCancelSession", slot: 1 }, 2))

    for (const script of w.state.scripts) {
      if ((script.phase === "live-bg" || script.phase === "resumed-bg") && !script.sessionDeleted) {
        out.push(choice<Action>({ op: "userCancelJob", runID: script.runID }, 2))
      }
    }

    const hasLiveScripts = w.state.scripts.some(
      (s) => s.phase === "live-fg" || s.phase === "live-bg" || s.phase === "resumed-bg",
    )
    const hasRunningShell = obs.daemonShells.some((d) => d.status === "running")
    const hasResumedBg = w.state.scripts.some((s) => s.phase === "resumed-bg")

    if (hasLiveScripts) {
      out.push(choice<Action>({ op: "plannedHandoff", withDaemon: true }, 4))
      if (!hasRunningShell) {
        out.push(choice<Action>({ op: "plannedHandoff", withDaemon: false }, 3))
      }
      out.push(choice<Action>({ op: "handoffFailureShutdown" }, 2))
      out.push(choice<Action>({ op: "crash" }, 2))
    }

    if (hasResumedBg) {
      out.push(choice<Action>({ op: "secondHandoffDuringResume", withDaemon: true }, 4))
      if (!hasRunningShell) {
        out.push(choice<Action>({ op: "secondHandoffDuringResume", withDaemon: false }, 3))
      }
    }

    if (w.state.scripts.some((s) => s.sessionID === app.onSessions[0] && !s.sessionDeleted)) {
      out.push(choice<Action>({ op: "deleteSession", slot: 0 }, 1))
    }
    if (w.state.scripts.some((s) => s.sessionID === app.onSessions[1] && !s.sessionDeleted)) {
      out.push(choice<Action>({ op: "deleteSession", slot: 1 }, 1))
    }

    if (w.state.needsSweep || obs.snapshotFiles.length > 0 || w.state.scripts.length > 0) {
      out.push(choice<Action>({ op: "sweep" }, w.state.needsSweep ? 5 : 1))
    }

    return out
  },

  act(w, action) {
    w.hosts.app.send(action)
  },

  reply(w, sent, rawReply) {
    const action = sent.action
    const reply = rawReply as Reply
    w.state.onSessions = [w.apps.app.onSessions[0], w.apps.app.onSessions[1]]
    w.state.offSession = w.apps.app.offSession

    if (reply.op === "startedScript" && action.op === "startScript") {
      w.state.scripts.push({
        tag: reply.tag,
        slot: action.slot,
        sessionID: reply.sessionID,
        callID: reply.callID,
        runID: reply.runID,
        background: action.background,
        kind: action.kind,
        expectedText: reply.expectedText,
        ...(reply.shellDaemonID !== undefined
          ? { shellDaemonID: reply.shellDaemonID, shellInitialPid: reply.shellInitialPid }
          : {}),
        resolved: false,
        restartsWhileInFlight: 0,
        phase: action.background ? "live-bg" : "live-fg",
        outcome: "pending",
        sessionDeleted: false,
        startedDuringHandoff: false,
        hitFailedHandoff: false,
      })
      return
    }

    if (reply.op === "startedFlagOff") {
      w.state.flagOffItems.push({
        tag: reply.tag,
        callID: reply.callID,
        kind: action.op === "startFlagOffDirectShell" ? "shell" : "script",
        ...(reply.daemonID !== undefined ? { daemonID: reply.daemonID } : {}),
        resolved: false,
      })
      return
    }

    if (action.op === "finishCall") {
      const script = w.state.scripts.find((s) => s.tag === action.tag)
      if (script) {
        script.resolved = true
        if (script.phase === "live-fg") {
          script.phase = "done"
          script.outcome = "completed-fg"
        } else if (script.phase === "live-bg" || script.phase === "resumed-bg") {
          script.phase = "done"
          script.outcome = "completed-notice"
        }
      }
      const fo = w.state.flagOffItems.find((f) => f.tag === action.tag)
      if (fo) fo.resolved = true
      return
    }

    if (action.op === "userCancelSession") {
      for (const script of w.state.scripts) {
        if (script.slot === action.slot && !script.sessionDeleted && script.phase === "live-fg") {
          script.phase = "done"
          script.outcome = "interrupted-fg"
        }
      }
      return
    }

    if (action.op === "userCancelJob") {
      const script = w.state.scripts.find((s) => s.runID === action.runID)
      if (script && (script.phase === "live-bg" || script.phase === "resumed-bg")) {
        script.phase = "done"
        script.outcome = "cancelled-notice"
      }
      return
    }

    if (action.op === "plannedHandoff" && reply.op === "handoffPrepared") {
      assert(reply.unresolvedStayedOpen, "handoff-never-waits", "handoff waited on running shell processes")
      w.state.handingOff = true
      for (const script of w.state.scripts) {
        if (script.sessionDeleted) continue
        if (script.phase === "live-fg" || script.phase === "live-bg" || script.phase === "resumed-bg") {
          const saved = reply.savedSnapshots.includes(`${script.runID}.snapshot`)
          if (responseKinds.has(script.kind)) {
            // The script's own references decide: only a response the saved state still reaches, unread, is live.
            assert(
              saved === (script.kind !== "held-response"),
              "suspend-refused-iff-live-response-reachable",
              `${script.kind} script ${script.runID} was ${saved ? "saved" : "not saved"} on handoff`,
            )
            script.phase = saved ? "handoff-saved" : "handoff-unsaved"
          } else if (script.kind !== "during-handoff" && isSaveable(script.kind)) {
            assert(
              reply.savedSnapshots.includes(`${script.runID}.snapshot`),
              "handoff-saves-saveable-script",
              `expected snapshot for ${script.runID} (${script.kind})`,
            )
            script.phase = "handoff-saved"
          } else {
            assert(
              !reply.savedSnapshots.includes(`${script.runID}.snapshot`),
              "handoff-never-saves-blocked-post",
              `POST script ${script.runID} must not be saved on handoff`,
            )
            script.phase = "handoff-unsaved"
          }
        }
      }
      return
    }

    if (action.op === "newScriptDuringHandoff" && reply.op === "refusedDuringHandoff") {
      assert(
        reply.text.includes("The server is restarting"),
        "new-scripts-refused-during-handoff",
        `expected restart refusal during handoff, got: ${reply.text}`,
      )
      w.state.scripts.push({
        tag: reply.tag,
        slot: 0,
        sessionID: reply.sessionID,
        callID: reply.callID,
        runID: "",
        background: action.background,
        kind: "during-handoff",
        expectedText: "",
        resolved: true,
        restartsWhileInFlight: 0,
        phase: "done",
        outcome: "refused-restarting",
        sessionDeleted: false,
        startedDuringHandoff: true,
        hitFailedHandoff: false,
      })
      return
    }

    if (action.op === "handoffFailureShutdown") {
      w.state.handingOff = false
      for (const script of w.state.scripts) {
        if (script.sessionDeleted) continue
        const live = script.phase === "live-fg" || script.phase === "live-bg" || script.phase === "resumed-bg"
        const saved =
          script.phase === "handoff-saved" || (live && script.kind !== "during-handoff" && isSaveable(script.kind))
        const unsaved =
          script.phase === "handoff-unsaved" || (live && script.kind !== "during-handoff" && !isSaveable(script.kind))
        if (!saved && !unsaved) continue
        const backgroundJob = script.background || script.restartsWhileInFlight > 0
        // A foreground call has no outbox row: its tool call ends in error and the replacement has nothing to report.
        // A snapshot saved by an earlier handoff is the exception, since discarding it reports the script once.
        if (!backgroundJob && script.phase !== "handoff-saved") {
          script.phase = "done"
          script.outcome = "interrupted-fg"
          continue
        }
        // A saved background job is released before the replacement server boots and settles as failed work. Every
        // other run is reported by the replacement from its outbox row.
        script.hitFailedHandoff = saved && backgroundJob
        script.phase = "done"
        script.outcome = "interrupted-notice"
      }
      return
    }

    if (action.op === "relaunch") {
      w.state.handingOff = false
      for (const script of w.state.scripts) {
        if (script.sessionDeleted) continue
        if (script.phase === "handoff-saved") {
          if (!script.resolved) script.restartsWhileInFlight += 1
          if (script.resolved) {
            script.phase = "done"
            script.outcome = "completed-notice"
          } else {
            script.phase = "resumed-bg"
          }
        } else if (script.phase === "handoff-unsaved") {
          script.phase = "done"
          script.outcome = "interrupted-notice"
        }
      }
      for (const fo of w.state.flagOffItems) {
        if (fo.kind === "script") fo.resolved = true
      }
      return
    }

    if (action.op === "versionMismatchRelaunch") {
      w.state.handingOff = false
      w.state.versionNum += 1
      for (const script of w.state.scripts) {
        if (script.sessionDeleted) continue
        if (script.phase === "handoff-saved" || script.phase === "handoff-unsaved") {
          script.phase = "done"
          script.outcome = "interrupted-notice"
        }
      }
      for (const fo of w.state.flagOffItems) {
        if (fo.kind === "script") fo.resolved = true
      }
      return
    }

    if (action.op === "secondHandoffDuringResume" && reply.op === "secondHandoffDone") {
      assert(reply.unresolvedStayedOpen, "handoff-never-waits", "second handoff waited on running shell processes")
      for (const script of w.state.scripts) {
        if (script.sessionDeleted) continue
        if (script.phase === "live-fg" || script.phase === "live-bg" || script.phase === "resumed-bg") {
          if (script.kind !== "during-handoff" && isSaveable(script.kind)) {
            if (!script.resolved) script.restartsWhileInFlight += 1
            script.phase = "resumed-bg"
          } else {
            script.phase = "done"
            script.outcome = "interrupted-notice"
          }
        }
      }
      for (const fo of w.state.flagOffItems) {
        if (fo.kind === "script") fo.resolved = true
      }
      return
    }

    if (action.op === "crash") {
      w.state.handingOff = false
      for (const script of w.state.scripts) {
        if (script.sessionDeleted) continue
        if (script.phase === "live-fg" || script.phase === "live-bg" || script.phase === "resumed-bg") {
          script.phase = "done"
          script.outcome = "interrupted-notice"
        }
      }
      for (const fo of w.state.flagOffItems) {
        if (fo.kind === "script") fo.resolved = true
      }
      return
    }

    if (action.op === "deleteSession" && reply.op === "deletedSession") {
      for (const script of w.state.scripts) {
        if (script.sessionID === reply.deletedID) {
          if (script.phase !== "done") {
            w.state.needsSweep = true
            w.state.sweptAfterUnreferenced = false
          }
          script.sessionDeleted = true
          script.phase = "done"
        }
      }
      return
    }

    if (action.op === "sweep") {
      w.state.needsSweep = false
      w.state.sweptAfterUnreferenced = true
    }
  },

  check(w) {
    const app = w.apps.app
    const obs = w.snapshots.app

    assert(
      app.flagOnOk,
      "flag-on-location-active",
      "full_codemode not active or shell still direct on flag-on location",
    )
    assert(app.flagOffOk, "flag-off-location-active", "full_codemode leaked onto flag-off location")
    expect(obs.tmpFiles, "no-dangling-tmp-files").toEqual([])

    // 1. Flag-off session untouched on the same server.
    const offObs = obs.sessions[app.offSession]
    if (offObs) {
      for (const notice of offObs.notices) {
        assert(notice.source !== "codemode", "flag-off-no-codemode-notices", `flag-off session got codemode notice`)
      }
      for (const part of offObs.parts) {
        if (part.name === "execute") {
          assert(!part.hasData, "flag-off-no-saved-data", "flag-off execute part saved durable data")
          assert(part.jobID === undefined, "flag-off-no-job-id", "flag-off execute part received a codemode jobID")
        }
      }
    }
    for (const fo of w.state.flagOffItems) {
      if (fo.kind === "script") {
        assert(app.world.http.getCount(fo.tag) <= 1, "flag-off-never-resumed", `flag-off GET ${fo.tag} ran twice`)
      }
      if (fo.daemonID !== undefined) {
        const ds = obs.daemonShells.find((d) => d.id === fo.daemonID)
        assert(!ds?.retain, "flag-off-shell-not-retained", `flag-off shell ${fo.daemonID} set retain: true`)
      }
    }

    // 2. Per-script invariants: HTTP safety, daemon PID preservation, single terminal outcome & notice.
    for (const script of w.state.scripts) {
      if (!script.startedDuringHandoff) {
        const sess = obs.sessions[script.sessionID]
        const part = sess?.parts.find((p) => p.id === script.callID)
        if (part) {
          assert(
            !part.text.includes("The server is restarting"),
            "new-scripts-refused-only-during-handoff",
            `script ${script.tag} refused outside handoff: ${part.text}`,
          )
        }
      }

      if (script.kind === "post") {
        assert(
          app.world.http.postCount(script.tag) <= 1,
          "post-never-sent-twice",
          `POST ${script.tag} sent ${app.world.http.postCount(script.tag)} times`,
        )
      }

      if (responseKinds.has(script.kind)) {
        // The fetch settled before the script waited, so a resume continues past it instead of sending it again.
        expect(app.world.http.bodies.get(script.tag) ?? 0, "settled-fetch-never-sent-again").toEqual(1)
      }

      if (script.kind === "get") {
        const count = app.world.http.getCount(script.tag)
        const limit = 1 + script.restartsWhileInFlight
        assert(
          count <= limit,
          "get-at-most-once-per-restart",
          `GET ${script.tag} sent ${count} times across ${script.restartsWhileInFlight} restarts (limit ${limit})`,
        )
      }

      if (script.kind === "shell" && script.shellDaemonID !== undefined) {
        const ds = obs.daemonShells.find((d) => d.id === script.shellDaemonID)
        if (ds) {
          expect(ds.pid, "saved-daemon-shells-keep-pid").toEqual(script.shellInitialPid ?? null)
          if (script.phase === "handoff-saved" || script.phase === "resumed-bg") {
            expect(ds.status, "saved-daemon-shell-stays-alive").toEqual("running")
          }
        }
      }

      if (script.sessionDeleted) continue

      const sess = obs.sessions[script.sessionID]
      assert(sess?.exists === true, "tracked-session-exists", `session ${script.sessionID} unexpectedly missing`)
      const notices = (sess?.notices ?? []).filter((n) => n.source === "codemode" && n.jobID === script.runID)
      assert(
        notices.length <= 1,
        "at-most-one-terminal-notice",
        `script ${script.runID} produced ${notices.length} codemode notices`,
      )

      if (script.phase !== "done") {
        expect(notices.length, "no-premature-terminal-notice").toEqual(0)
        continue
      }

      const part = sess?.parts.find((p) => p.id === script.callID)
      if (script.outcome === "refused-restarting") {
        expect(notices.length, "refused-script-no-notice").toEqual(0)
        assert(
          (part?.text ?? "").includes("The server is restarting"),
          "refused-script-message",
          `expected restart refusal, got ${part?.text}`,
        )
      } else if (script.outcome === "completed-fg") {
        expect(notices.length, "fg-completed-no-bg-notice").toEqual(0)
        expect(part?.status, "fg-completed-part-status").toEqual("completed")
        assert(
          (part?.text ?? "").includes(script.expectedText),
          "fg-completed-output",
          `expected ${script.expectedText} in ${part?.text}`,
        )
      } else if (script.outcome === "interrupted-fg") {
        expect(notices.length, "fg-interrupted-no-bg-notice").toEqual(0)
        expect(part?.status, "fg-interrupted-part-status").toEqual("error")
      } else if (script.outcome === "cancelled-notice") {
        expect(notices.length, "user-cancelled-job-notice").toEqual(1)
        expect(notices[0]?.state, "user-cancelled-job-state").toEqual("cancelled")
        assert(
          obs.codemodeJobs.every((job) => job.id !== script.runID),
          "user-cancelled-job-cleared",
          `expected the cancelled job row for ${script.runID} to be cleared`,
        )
      } else if (script.outcome === "completed-notice") {
        expect(notices.length, "exactly-one-terminal-notice").toEqual(1)
        expect(notices[0]?.state, "completed-notice-state").toEqual("completed")
        assert(
          (notices[0]?.text ?? "").includes(script.expectedText),
          "completed-notice-output",
          `expected ${script.expectedText} in notice ${notices[0]?.text}`,
        )
      } else if (script.outcome === "interrupted-notice") {
        expect(notices.length, "exactly-one-terminal-notice").toEqual(1)
        // A failed handoff releases the job to settle as failed work, while a restart without a next server
        // cancels it.
        expect(notices[0]?.state, "interrupted-notice-state").toEqual(script.hitFailedHandoff ? "error" : "cancelled")
        assert(
          (notices[0]?.text ?? "").includes("Interrupted by server restart."),
          "interrupted-notice-text",
          `expected Interrupted by server restart., got ${notices[0]?.text}`,
        )
      }
    }

    // 3. Quiescence leak checks: when no script is live or handing off, nothing may remain leaked.
    const anyActiveScript = w.state.scripts.some((s) => s.phase !== "done")
    if (!anyActiveScript && !w.state.handingOff) {
      expect(obs.codemodeJobs, "no-leaked-codemode-jobs-at-quiescence").toEqual([])
      if (w.state.sweptAfterUnreferenced) {
        expect(obs.snapshotFiles, "no-leaked-snapshots-at-quiescence").toEqual([])
      }
      for (const script of w.state.scripts) {
        if (script.shellDaemonID !== undefined) {
          const ds = obs.daemonShells.find((d) => d.id === script.shellDaemonID)
          assert(
            ds?.status !== "running",
            "no-leaked-running-shells-at-quiescence",
            `script ${script.tag} (outcome=${script.outcome}, deleted=${script.sessionDeleted}) leaked running shell ${script.shellDaemonID}`,
          )
          assert(
            !ds?.retain,
            "no-leaked-retained-shells-at-quiescence",
            `script ${script.tag} (outcome=${script.outcome}, deleted=${script.sessionDeleted}) leaked retained shell ${script.shellDaemonID}`,
          )
        }
      }
      for (const child of obs.agentChildren) {
        assert(
          !child.claimed,
          "no-leaked-claimed-agent-children",
          `agent() child ${child.id} kept execution claim at quiescence`,
        )
      }
    }
  },
})

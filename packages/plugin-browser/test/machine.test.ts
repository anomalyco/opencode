import { describe, expect, test } from "bun:test"
import { Session } from "@opencode/schema/session"
import { Schema } from "effect"
import { BrowserMachine } from "../src/machine.js"
import { Browser } from "../src/rpc.js"

const sessionID = Session.ID.make("ses_browser")
const other = Session.ID.make("ses_other")
const tabID = Browser.TabID.make(`tab_${crypto.randomUUID()}`)
const tab = {
  id: tabID,
  url: "https://example.com/",
  title: "Example",
  loading: false,
  canGoBack: false,
  canGoForward: false,
  generation: 1,
}
const command: Browser.Command = { action: { type: "tabs.list" }, files: [] }
const success = Schema.decodeUnknownSync(Browser.Outcome)({
  type: "success",
  result: { value: { ok: true }, files: [] },
})
const failure = Schema.decodeUnknownSync(Browser.Outcome)({ type: "failure", code: "navigation", message: "Blocked" })

type Event = BrowserMachine.ConnectionEvent

function run(state: BrowserMachine.ConnectionState, ...events: Event[]) {
  return events.reduce(
    (result, event) => {
      const next = BrowserMachine.transitionConnection(result.state, event)
      return { state: next.state, effects: [...result.effects, ...next.effects] }
    },
    { state, effects: [] as BrowserMachine.ConnectionEffect[] },
  )
}

/** `attach.started` with the attempt the driver reads from `selectNextAttempt` at that moment. */
function attach(state: BrowserMachine.ConnectionState, connectionID: string, id = sessionID): Event {
  return { type: "attach.started", sessionID: id, attempt: BrowserMachine.selectNextAttempt(state), connectionID }
}

function entry(state: BrowserMachine.ConnectionState, id = sessionID) {
  return state.sessions.get(id)
}

function syncs(effects: readonly BrowserMachine.ConnectionEffect[]) {
  return effects.flatMap((effect) => (effect.type === "sync-permissions" ? [effect] : []))
}

function lastSync(effects: readonly BrowserMachine.ConnectionEffect[]) {
  const sync = syncs(effects).at(-1)
  if (!sync) throw new Error("expected a permission sync")
  return sync
}

function synced(attempt: number, id = sessionID): Event {
  return { type: "permissions.synced", sessionID: id, attempt }
}

function controls(effects: readonly BrowserMachine.ConnectionEffect[]) {
  return effects.flatMap((effect) => (effect.type === "emit-control" ? [effect.control] : []))
}

function settlements(effects: readonly BrowserMachine.ConnectionEffect[]) {
  return effects.flatMap((effect) => (effect.type === "settle-request" ? [effect] : []))
}

function message(settlement: BrowserMachine.RequestSettlement) {
  return settlement.ok ? undefined : settlement.error.message
}

/** An attached `conn_1`, as the desktop sees it once its grant succeeded. */
function attached(connectionID = "conn_1") {
  const initial = BrowserMachine.createConnectionState()
  const started = run(initial, attach(initial, connectionID))
  return run(started.state, synced(lastSync(started.effects).attempt)).state
}

function started(requestID: string, connectionID = "conn_1"): Event {
  return { type: "request.started", sessionID, connectionID, requestID, command }
}

describe("attachment replace", () => {
  test("a replaced attachment never revokes its replacement's grant", () => {
    const first = attached()
    const replace = run(first, attach(first, "conn_2"))
    expect(replace.effects).toContainEqual({ type: "close-attachment", attempt: 1, outcome: "replaced" })
    expect(entry(replace.state)?.status).toBe("attaching")

    // conn_1's RPC scope ends after the replace; that must not touch the session.
    const closed = BrowserMachine.transitionConnection(replace.state, {
      type: "attach.closed",
      sessionID,
      attempt: 1,
    })
    expect(closed.state).toBe(replace.state)
    expect(closed.effects).toEqual([])

    const done = run(replace.state, synced(lastSync(replace.effects).attempt))
    expect(controls(done.effects)).toEqual([{ type: "attached", connectionID: "conn_2", version: 4 }])
    expect(syncs([...replace.effects, ...done.effects]).every((sync) => sync.allow)).toBe(true)
    expect(entry(done.state)).toMatchObject({ status: "attached", connectionID: "conn_2" })
  })

  test("a re-attach waits for the revoke in flight, then grants", () => {
    // Closing an attached connection enters grace without revoking; re-attaching within grace keeps the grant.
    const withTab = run(attached(), {
      type: "state.updated",
      sessionID,
      connectionID: "conn_1",
      browserState: { tabs: [tab], focusedTabID: tabID },
    }).state
    const closed = run(withTab, { type: "attach.closed", sessionID, attempt: 1 })
    expect(entry(closed.state)).toMatchObject({ status: "reconnecting", attempt: 1 })
    expect(syncs(closed.effects)).toEqual([])
    expect(closed.effects).toContainEqual({ type: "start-grace", sessionID, attempt: 1 })
    expect(BrowserMachine.selectTarget(closed.state, sessionID, { type: "tabs.list" })).toMatchObject({
      ok: false,
      error: { message: expect.stringContaining("reconnecting") },
    })

    // A replacement that drops mid-handshake returns to reconnecting under the original grace deadline.
    const flapped = run(closed.state, attach(closed.state, "conn_flap"))
    const flapGrant = lastSync(flapped.effects)
    const flapClosed = run(flapped.state, { type: "attach.closed", sessionID, attempt: 3 })
    expect(entry(flapClosed.state)).toMatchObject({
      status: "reconnecting",
      attempt: 1,
      sync: { attempt: flapGrant.attempt, allow: true },
    })
    expect(flapClosed.effects).toEqual([{ type: "close-attachment", attempt: 3, outcome: "closed" }])

    const resumed = run(flapClosed.state, attach(flapClosed.state, "conn_2"))
    expect(resumed.effects).toEqual([])
    const reattached = run(resumed.state, synced(flapGrant.attempt))
    expect(reattached.effects).toContainEqual({ type: "end-grace", sessionID, reconnected: true })
    expect(controls(reattached.effects)).toEqual([{ type: "attached", connectionID: "conn_2", version: 4 }])
    expect(BrowserMachine.selectTarget(reattached.state, sessionID, { type: "back", tabID })).toMatchObject({
      ok: true,
      connectionID: "conn_2",
      tab,
    })

    // Once grace expires without a reconnect, the revoke starts and a later attach waits for it.
    const dropped = run(reattached.state, { type: "attach.closed", sessionID, attempt: 5 })
    const expired = run(dropped.state, { type: "grace.expired", sessionID, attempt: 5 })
    const revoke = lastSync(expired.effects)
    expect(revoke).toMatchObject({ allow: false })

    const reattach = run(expired.state, attach(expired.state, "conn_3"))
    expect(reattach.effects).toEqual([])
    expect(entry(reattach.state)).toMatchObject({
      status: "attaching",
      sync: { attempt: revoke.attempt, allow: false },
    })

    const revoked = run(reattach.state, synced(revoke.attempt))
    const grant = lastSync(revoked.effects)
    expect(grant).toMatchObject({ allow: true })
    expect(controls(revoked.effects)).toEqual([])

    const done = run(revoked.state, synced(grant.attempt))
    expect(controls(done.effects)).toEqual([{ type: "attached", connectionID: "conn_3", version: 4 }])
  })

  test("a replace while attaching reuses the grant in flight and hands `attached` only to the replacement", () => {
    const initial = BrowserMachine.createConnectionState()
    const first = run(initial, attach(initial, "conn_1"))
    const grant = lastSync(first.effects)
    const replace = run(first.state, attach(first.state, "conn_2"))
    expect(replace.effects).toEqual([{ type: "close-attachment", attempt: 1, outcome: "replaced" }])

    const done = run(replace.state, synced(grant.attempt))
    expect(controls(done.effects)).toEqual([{ type: "attached", connectionID: "conn_2", version: 4 }])
  })
})

describe("handshake", () => {
  test("no tool reaches an attachment before its grant succeeds", () => {
    const initial = BrowserMachine.createConnectionState()
    const first = run(initial, attach(initial, "conn_1"))
    expect(controls(first.effects)).toEqual([])
    expect(BrowserMachine.selectTarget(first.state, sessionID, { type: "tabs.list" })).toMatchObject({
      ok: false,
      error: { message: expect.stringContaining("still connecting") },
    })

    const early = BrowserMachine.transitionConnection(first.state, started("req_1"))
    expect(early.state).toBe(first.state)
    expect(early.effects).toEqual([
      { type: "settle-request", requestID: "req_1", settlement: { ok: false, error: expect.anything() } },
    ])

    const report = BrowserMachine.transitionConnection(first.state, {
      type: "state.updated",
      sessionID,
      connectionID: "conn_1",
      browserState: { tabs: [tab], focusedTabID: tabID },
    })
    expect(report.state).toBe(first.state)

    const done = run(first.state, synced(lastSync(first.effects).attempt))
    expect(controls(done.effects)).toEqual([{ type: "attached", connectionID: "conn_1", version: 4 }])
    expect(BrowserMachine.selectTarget(done.state, sessionID, { type: "tabs.list" })).toMatchObject({
      ok: true,
      connectionID: "conn_1",
    })
  })

  test.each(["attach.closed", "session.moved"] as const)(
    "%s while attaching never sends `attached` and revokes after the grant settles",
    (type) => {
      const initial = BrowserMachine.createConnectionState()
      const first = run(initial, attach(initial, "conn_1"))
      const grant = lastSync(first.effects)
      const closed = run(first.state, type === "attach.closed" ? { type, sessionID, attempt: 1 } : { type, sessionID })
      expect(closed.effects).toEqual([{ type: "close-attachment", attempt: 1, outcome: "closed" }])

      const settled = run(closed.state, synced(grant.attempt))
      expect(controls(settled.effects)).toEqual([])
      const revoke = lastSync(settled.effects)
      expect(revoke).toMatchObject({ allow: false })

      const done = run(settled.state, synced(revoke.attempt))
      expect(entry(done.state)).toBeUndefined()
      expect(done.effects).toEqual([])
    },
  )

  test("a request for an attachment that closed after the tool selected it is never sent", () => {
    const first = attached()
    expect(BrowserMachine.selectTarget(first, sessionID, { type: "tabs.list" })).toMatchObject({
      ok: true,
      connectionID: "conn_1",
    })
    const replaced = run(first, attach(first, "conn_2"))
    const synced2 = run(replaced.state, synced(lastSync(replaced.effects).attempt)).state

    const late = BrowserMachine.transitionConnection(synced2, started("req_1", "conn_1"))
    expect(late.state).toBe(synced2)
    expect(late.effects).toHaveLength(1)
    expect(message(settlements(late.effects)[0]!.settlement)).toContain("no action ran")
  })
})

describe("permission syncs", () => {
  test.each([
    { type: "permissions.failed" as const, error: new Error("session gone") },
    { type: "permissions.timed-out" as const },
  ])("a grant that ends with $type fails the attach and revokes what it may have written", (failed) => {
    const initial = BrowserMachine.createConnectionState()
    const first = run(initial, attach(initial, "conn_1"))
    const grant = lastSync(first.effects)
    const next = run(first.state, { ...failed, sessionID, attempt: grant.attempt })
    expect(next.effects).toContainEqual({ type: "close-attachment", attempt: 1, outcome: "unavailable" })
    expect(next.effects.some((effect) => effect.type === "warn")).toBe(true)
    expect(controls(next.effects)).toEqual([])
    const revoke = lastSync(next.effects)
    expect(revoke).toMatchObject({ allow: false })

    const done = run(next.state, { type: "permissions.failed", sessionID, attempt: revoke.attempt, error: undefined })
    expect(entry(done.state)).toBeUndefined()
    expect(syncs(done.effects)).toEqual([])
  })

  test("a failed revoke before a re-attach still grants the new attachment", () => {
    const closed = run(attached(), { type: "attach.closed", sessionID, attempt: 1 })
    const expired = run(closed.state, { type: "grace.expired", sessionID, attempt: 1 })
    const reattach = run(expired.state, attach(expired.state, "conn_2"))
    const next = run(reattach.state, {
      type: "permissions.timed-out",
      sessionID,
      attempt: lastSync(expired.effects).attempt,
    })
    expect(lastSync(next.effects)).toMatchObject({ allow: true })
    expect(entry(next.state)).toMatchObject({ status: "attaching", connectionID: "conn_2" })
  })

  test("stale sync results and stale attach events change nothing", () => {
    const initial = BrowserMachine.createConnectionState()
    const first = run(initial, attach(initial, "conn_1"))
    for (const event of [
      synced(99),
      { type: "permissions.failed", sessionID, attempt: 99, error: undefined },
      { type: "permissions.timed-out", sessionID, attempt: 99 },
      synced(lastSync(first.effects).attempt, other),
      { type: "attach.closed", sessionID, attempt: 99 },
      { type: "attach.started", sessionID, attempt: 1, connectionID: "conn_9" },
    ] satisfies Event[]) {
      const next = BrowserMachine.transitionConnection(first.state, event)
      expect(next.state).toBe(first.state)
      expect(next.effects).toEqual([])
    }
  })
})

describe("reconcileBrowserPermissions", () => {
  const user = { action: "bash", resource: "*", effect: "ask" } as const
  const allows = BrowserMachine.ACCESS.map((rule) => ({ ...rule, effect: "allow" as const }))
  // A grant some versions wrote: the browser allow alone.
  const partial = [allows[0]!]

  test("granting what is already granted writes nothing", () => {
    expect(BrowserMachine.reconcileBrowserPermissions([user, ...allows], true)).toBeUndefined()
    expect(BrowserMachine.reconcileBrowserPermissions([user], false)).toBeUndefined()
    expect(BrowserMachine.reconcileBrowserPermissions(undefined, false)).toBeUndefined()
  })

  test("revoking removes every duplicate and keeps the user's rules in order", () => {
    expect(BrowserMachine.reconcileBrowserPermissions([...allows, user, ...allows], false)).toEqual([user])
    expect(BrowserMachine.reconcileBrowserPermissions([...allows, user, ...allows], true)).toEqual([user, ...allows])
    expect(BrowserMachine.reconcileBrowserPermissions(undefined, true)).toEqual(allows)
  })

  test("a grant that allowed the browser alone is revoked and replaced in full", () => {
    expect(BrowserMachine.reconcileBrowserPermissions([user, ...partial], false)).toEqual([user])
    expect(BrowserMachine.reconcileBrowserPermissions([user, ...partial], true)).toEqual([user, ...allows])
  })

  test("browser denies are not browser allows", () => {
    const deny = { action: "browser", resource: "*", effect: "deny" } as const
    expect(BrowserMachine.reconcileBrowserPermissions([deny], false)).toBeUndefined()
  })
})

describe("selectBrowserRule", () => {
  const rule = (action: string, effect: "allow" | "deny" | "ask", resource = "*") => ({ action, resource, effect })
  const effect = (rules: ReturnType<typeof rule>[], operation: string) =>
    BrowserMachine.selectBrowserRule(rules, operation)?.effect

  test("the last rule whose action and resource match decides", () => {
    expect(effect([rule("browser", "deny")], "tabs.list")).toBe("deny")
    expect(effect([rule("*", "deny"), rule("read", "allow")], "tabs.list")).toBe("deny")
    expect(effect([rule("brow*", "deny")], "tabs.list")).toBe("deny")
    expect(effect([rule("browser", "deny"), rule("*", "ask")], "tabs.list")).toBe("ask")
    expect(effect([rule("browser", "deny"), rule("browser", "allow", "tabs.list")], "tabs.list")).toBe("allow")
    expect(effect([rule("browser", "deny"), rule("browser", "allow", "tabs.list")], "evaluate")).toBe("deny")
    expect(effect([], "tabs.list")).toBeUndefined()
  })

  test("resource patterns name operations", () => {
    expect(effect([rule("browser", "deny", "files.*")], "files.upload")).toBe("deny")
    expect(effect([rule("browser", "deny", "files.*")], "tabs.list")).toBeUndefined()
    expect(effect([rule("browser", "deny", "https://bank.example/*")], "tabs.list")).toBeUndefined()
  })

  test("other actions and literal regex characters do not match", () => {
    expect(effect([rule("browsers", "deny"), rule("b.owser", "deny")], "tabs.list")).toBeUndefined()
  })
})

describe("requests", () => {
  const live = () => {
    const state = attached()
    return run(state, started("req_1"))
  }

  test("a started request dispatches once and keeps its command for the desktop", () => {
    const next = live()
    expect(next.effects).toEqual([{ type: "dispatch-command", sessionID, connectionID: "conn_1", requestID: "req_1" }])
    expect(BrowserMachine.selectPendingCommand(next.state, sessionID, "conn_1", "req_1")).toBe(command)
    expect(BrowserMachine.selectPendingCommand(next.state, sessionID, "conn_2", "req_1")).toBeUndefined()
  })

  test.each([
    { outcome: success, expected: { ok: true, result: { value: { ok: true }, files: [] } } },
    {
      outcome: failure,
      expected: { ok: false, error: expect.objectContaining({ message: "[browser.navigation] Blocked" }) },
    },
  ])("a result settles the request ($outcome.type)", ({ outcome, expected }) => {
    const next = run(live().state, {
      type: "request.settled",
      sessionID,
      connectionID: "conn_1",
      requestID: "req_1",
      outcome,
    })
    expect(next.effects).toEqual([{ type: "settle-request", requestID: "req_1", settlement: expected }])
    expect(BrowserMachine.selectPendingCommand(next.state, sessionID, "conn_1", "req_1")).toBeUndefined()
  })

  test("a failed dispatch settles without a cancel", () => {
    const next = run(live().state, {
      type: "request.dispatch-failed",
      sessionID,
      connectionID: "conn_1",
      requestID: "req_1",
      error: new Error("bus closed"),
    })
    expect(controls(next.effects)).toEqual([])
    expect(message(settlements(next.effects)[0]!.settlement)).toContain("Could not dispatch browser.tabs.list")
  })

  test("a timeout settles and cancels on the desktop", () => {
    const next = run(live().state, { type: "request.timed-out", sessionID, connectionID: "conn_1", requestID: "req_1" })
    expect(message(settlements(next.effects)[0]!.settlement)).toContain("[browser.timeout]")
    expect(controls(next.effects)).toEqual([{ type: "cancel", connectionID: "conn_1", requestID: "req_1" }])
  })

  test("an interrupted caller cancels on the desktop without a settlement", () => {
    const next = run(live().state, { type: "request.cancelled", sessionID, connectionID: "conn_1", requestID: "req_1" })
    expect(next.effects).toEqual([
      { type: "emit-control", control: { type: "cancel", connectionID: "conn_1", requestID: "req_1" } },
    ])
  })

  test("a close fails pending requests as possibly run, without a cancel", () => {
    const next = run(live().state, { type: "attach.closed", sessionID, attempt: 1 })
    expect(controls(next.effects)).toEqual([])
    expect(message(settlements(next.effects)[0]!.settlement)).toContain("the action may already have run")
  })

  test("late results after a settlement change nothing", () => {
    const settled = run(live().state, {
      type: "request.settled",
      sessionID,
      connectionID: "conn_1",
      requestID: "req_1",
      outcome: success,
    }).state
    for (const event of [
      { type: "request.settled", sessionID, connectionID: "conn_1", requestID: "req_1", outcome: success },
      { type: "request.timed-out", sessionID, connectionID: "conn_1", requestID: "req_1" },
      { type: "request.cancelled", sessionID, connectionID: "conn_1", requestID: "req_1" },
      { type: "request.dispatch-failed", sessionID, connectionID: "conn_1", requestID: "req_1", error: undefined },
    ] satisfies Event[]) {
      const next = BrowserMachine.transitionConnection(settled, event)
      expect(next.state).toBe(settled)
      expect(next.effects).toEqual([])
    }
  })
})

describe("browser state", () => {
  test("the reported inventory resolves tab targets; another connection's report is ignored", () => {
    const state = attached()
    const browserState = { tabs: [tab], focusedTabID: tabID }
    const stale = BrowserMachine.transitionConnection(state, {
      type: "state.updated",
      sessionID,
      connectionID: "conn_2",
      browserState,
    })
    expect(stale.state).toBe(state)
    expect(BrowserMachine.selectTarget(state, sessionID, { type: "back", tabID })).toMatchObject({
      ok: false,
      error: { message: expect.stringContaining("[browser.tab_unavailable]") },
    })

    const next = run(state, { type: "state.updated", sessionID, connectionID: "conn_1", browserState })
    expect(BrowserMachine.selectTarget(next.state, sessionID, { type: "back", tabID })).toMatchObject({ ok: true, tab })
  })

  test("a closed or foreign tab ID fails with the open tabs, at most ten", () => {
    const closed = Browser.TabID.make(`tab_${crypto.randomUUID()}`)
    const target = (tabs: Browser.Tab[]) =>
      BrowserMachine.selectTarget(
        run(attached(), {
          type: "state.updated",
          sessionID,
          connectionID: "conn_1",
          browserState: { tabs, focusedTabID: null },
        }).state,
        sessionID,
        { type: "reload", tabID: closed },
      )
    expect(target([])).toMatchObject({
      ok: false,
      error: {
        message: `[browser.tab_unavailable] No open tab in this session has the ID ${closed}; it was closed or came from another session. This session has no open tabs. Open one with browser.tabs.open({ url }). Never use a request ID, file ID, or element ref as a tabID.`,
      },
    })
    expect(target([tab])).toMatchObject({
      error: { message: expect.stringContaining(`Open tabs: ${tabID} (${tab.url}). Use one of these IDs.`) },
    })
    const many = Array.from({ length: 12 }, () => ({ ...tab, id: Browser.TabID.make(`tab_${crypto.randomUUID()}`) }))
    const message = (target(many) as { readonly error: { readonly message: string } }).error.message
    expect(message).toContain(
      `${many[9]!.id} (${tab.url}), and 2 more from browser.tabs.list({}). Use one of these IDs.`,
    )
    expect(message).not.toContain(many[10]!.id)
  })
})

describe("session lifecycle", () => {
  test("deleting an attached session closes it without a revoke", () => {
    const next = run(attached(), { type: "session.deleted", sessionID })
    expect(next.effects).toEqual([{ type: "close-attachment", attempt: 1, outcome: "closed" }])
    expect(entry(next.state)).toBeUndefined()
  })

  test("deleting an attaching session ends after its grant settles, without a revoke", () => {
    const initial = BrowserMachine.createConnectionState()
    const first = run(initial, attach(initial, "conn_1"))
    const deleted = run(first.state, { type: "session.deleted", sessionID })
    expect(entry(deleted.state)).toMatchObject({ status: "revoking", deleted: true })

    const done = run(deleted.state, synced(lastSync(first.effects).attempt))
    expect(entry(done.state)).toBeUndefined()
    expect(done.effects).toEqual([])
  })

  test("moving an attached session revokes its grant", () => {
    const next = run(attached(), { type: "session.moved", sessionID })
    expect(next.effects).toContainEqual({ type: "close-attachment", attempt: 1, outcome: "closed" })
    expect(lastSync(next.effects)).toMatchObject({ allow: false })

    // Moving or deleting a session in disconnect grace cancels grace and revokes or clears immediately.
    const reconnecting = run(attached(), { type: "attach.closed", sessionID, attempt: 1 }).state
    const moved = run(reconnecting, { type: "session.moved", sessionID })
    expect(moved.effects).toContainEqual({ type: "end-grace", sessionID, reconnected: false })
    expect(lastSync(moved.effects)).toMatchObject({ allow: false })

    const deleted = run(reconnecting, { type: "session.deleted", sessionID })
    expect(deleted.effects).toEqual([{ type: "end-grace", sessionID, reconnected: false }])
    expect(entry(deleted.state)).toBeUndefined()
  })
})

describe("disposal", () => {
  test("an idle plugin drains at once", () => {
    const next = run(BrowserMachine.createConnectionState(), { type: "disposed" })
    expect(next.effects).toEqual([{ type: "notify-drained" }])
    expect(BrowserMachine.isConnectionDisposed(next.state)).toBe(true)
  })

  test("disposal closes every attachment at once and drains only when the last revoke settles", () => {
    const first = attached()
    const withOther = run(first, attach(first, "conn_other", other))
    const otherGrant = lastSync(withOther.effects)
    const disposed = run(withOther.state, { type: "disposed" })
    expect(disposed.effects).toContainEqual({ type: "close-attachment", attempt: 1, outcome: "closed" })
    expect(disposed.effects).toContainEqual({ type: "close-attachment", attempt: 3, outcome: "closed" })
    expect(disposed.effects).not.toContainEqual({ type: "notify-drained" })
    expect(BrowserMachine.selectTarget(disposed.state, sessionID, { type: "tabs.list" }).ok).toBe(false)
    expect(BrowserMachine.selectAttachment(disposed.state, sessionID, "conn_1")).toBeUndefined()

    const revoke = lastSync(disposed.effects)
    const firstDone = run(disposed.state, synced(revoke.attempt))
    expect(firstDone.effects).toEqual([])

    // The other session's grant was still in flight; it is revoked before the plugin drains.
    const otherSettled = run(firstDone.state, synced(otherGrant.attempt, other))
    const otherRevoke = lastSync(otherSettled.effects)
    expect(otherRevoke).toMatchObject({ sessionID: other, allow: false })
    expect(otherSettled.effects).not.toContainEqual({ type: "notify-drained" })

    const drained = run(otherSettled.state, synced(otherRevoke.attempt, other))
    expect(drained.effects).toEqual([{ type: "notify-drained" }])
    expect(drained.state.sessions.size).toBe(0)

    // Disposing while a session is in disconnect grace cancels grace and revokes its grant before draining.
    const reconnecting = run(attached(), { type: "attach.closed", sessionID, attempt: 1 }).state
    const disposedGrace = run(reconnecting, { type: "disposed" })
    expect(disposedGrace.effects).toContainEqual({ type: "end-grace", sessionID, reconnected: false })
    const graceRevoke = lastSync(disposedGrace.effects)
    expect(graceRevoke).toMatchObject({ allow: false })
    expect(run(disposedGrace.state, synced(graceRevoke.attempt)).effects).toEqual([{ type: "notify-drained" }])
  })

  test("a disposed plugin rejects requests and ignores attachments", () => {
    const disposed = run(BrowserMachine.createConnectionState(), { type: "disposed" }).state
    const request = BrowserMachine.transitionConnection(disposed, started("req_1"))
    expect(request.state).toBe(disposed)
    expect(message(settlements(request.effects)[0]!.settlement)).toContain("no action ran")
    const late = BrowserMachine.transitionConnection(disposed, attach(disposed, "conn_1"))
    expect(late.state).toBe(disposed)
    expect(late.effects).toEqual([])
  })
})

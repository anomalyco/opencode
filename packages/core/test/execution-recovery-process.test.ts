import { Database } from "bun:sqlite"
import { expect, test } from "bun:test"
import { join } from "node:path"
import { tmpdir } from "./fixture/tmpdir"

interface Message {
  readonly type: string
  readonly sessionID?: string
  readonly childID?: string
  readonly parentID?: string
  readonly notificationID?: string
  readonly restarts?: number
  readonly requests?: number
  readonly error?: string
}

function processes(root: string) {
  const databasePath = join(root, "shared.db")
  const workers: ReturnType<typeof boot>[] = []
  function boot() {
    const events: Message[] = []
    const child = Bun.spawn(
      [process.execPath, join(import.meta.dir, "fixture/execution-recovery-worker.ts"), databasePath, root],
      {
        stdout: "ignore",
        stderr: "inherit",
        ipc(message: Message) {
          events.push(message)
        },
      },
    )
    const next = async (type: string) => {
      const timeout = Date.now() + 20_000
      while (Date.now() < timeout) {
        const failure = events.find((event) => event.type === "error")
        if (failure) throw new Error(failure.error)
        const index = events.findIndex((event) => event.type === type)
        if (index >= 0) return events.splice(index, 1)[0]
        if (child.exitCode !== null) throw new Error(`Worker exited with ${child.exitCode}`)
        await Bun.sleep(10)
      }
      throw new Error(`Worker did not send ${type}`)
    }
    return { child, next, has: (type: string) => events.some((event) => event.type === type) }
  }
  const start = async () => {
    const worker = boot()
    workers.push(worker)
    await worker.next("ready")
    return worker
  }

  const close = async () => {
    for (const worker of workers) worker.child.kill("SIGKILL")
    await Promise.all(workers.map((worker) => worker.child.exited))
  }
  return { databasePath, start, close }
}

async function waitForRunningTool(database: Database) {
  const deadline = Date.now() + 15_000
  while (
    !database
      .query("SELECT 1 FROM session_part WHERE type = 'tool' AND json_extract(data, '$.state.status') = 'running'")
      .get()
  ) {
    if (Date.now() >= deadline) throw new Error("The owner did not persist its tool call")
    await Bun.sleep(10)
  }
}

test("restart recovery leaves a live turn alone and claims a dead owner only once", async () => {
  await using root = await tmpdir()
  const { databasePath, start, close } = processes(root.path)
  try {
    const owner = await start()
    owner.child.send({ type: "start" })
    // The owner has initialized the database. Start both peers while its Location loads.
    const [started, peer, other] = await Promise.all([owner.next("started"), start(), start()])
    const { sessionID, notificationID } = started
    if (!sessionID || !notificationID) throw new Error("The owner did not start its work")
    const key = `session:${sessionID}`
    const jobKey = `job:${notificationID}`
    const db = new Database(databasePath)
    using database = db
    const lease = () =>
      database.query<{ generation: string }, [string]>("SELECT generation FROM execution_lease WHERE key = ?").get(key)
    await waitForRunningTool(database)
    const original = lease()
    if (!original) throw new Error("The running Session has no owner")
    const attempts = () =>
      database
        .query<{ resume_attempts: number }, [string]>("SELECT resume_attempts FROM session_v2 WHERE id = ?")
        .get(sessionID)?.resume_attempts

    peer.child.send({ type: "recover" })
    await peer.next("recovered")
    peer.child.send({ type: "wake", sessionID })
    await peer.next("woke")
    expect(database.query("SELECT status FROM job WHERE notification_id = ?").get(notificationID)).toEqual({
      status: "running",
    })
    peer.child.send({ type: "read", sessionID })
    expect(await peer.next("history")).toMatchObject({ restarts: 0, requests: 0, tools: ["running"] })
    expect(lease()).toEqual(original)
    expect(attempts()).toBe(0)

    owner.child.kill("SIGKILL")
    await owner.child.exited
    database.run("UPDATE execution_lease SET expires_at = 0 WHERE key IN (?, ?)", [key, jobKey])
    const peers = [peer, other]
    for (const worker of peers) worker.child.send({ type: "recover" })
    await Promise.all(peers.map((worker) => worker.next("recovered")))
    const deadlineForModel = Date.now() + 15_000
    while (!peers.some((worker) => worker.has("model"))) {
      if (Date.now() >= deadlineForModel) throw new Error("Neither recoverer started the model")
      await Bun.sleep(10)
    }
    for (const worker of peers) worker.child.send({ type: "read", sessionID })
    const histories = await Promise.all(peers.map((worker) => worker.next("history")))
    const winnerIndex = histories.findIndex((history) => history.requests === 1)
    expect(histories.map((history) => history.requests).sort()).toEqual([0, 1])
    const winner = peers[winnerIndex]
    const loser = peers[1 - winnerIndex]
    expect(attempts()).toBe(1)
    const successor = lease()
    expect(successor).not.toBeNull()
    expect(successor).not.toEqual(original)
    loser.child.send({ type: "stale", sessionID, generation: original.generation })
    expect(await loser.next("stale-result")).toMatchObject({ rejected: true })
    expect(lease()).toEqual(successor)
    expect(attempts()).toBe(1)
    expect(database.query("SELECT status FROM job WHERE notification_id = ?").get(notificationID)).toBeNull()

    winner.child.send({ type: "finish", sessionID })
    await winner.next("finished")
    expect(lease()).toBeNull()
    expect(attempts()).toBe(0)
    loser.child.send({ type: "recover" })
    await loser.next("recovered")
    loser.child.send({ type: "read", sessionID })
    expect(await loser.next("history")).toMatchObject({
      restarts: 1,
      requests: 0,
      tools: ["error"],
      stale: false,
      outcome: "succeeded",
    })
  } finally {
    await close()
  }
  // Each process loads the real Core graph. Keep the per-test budget above the cold startup on Windows.
}, 60_000)

test("scheduled recovery resumes an orphaned turn after both leases expire", async () => {
  await using root = await tmpdir()
  const { databasePath, start, close } = processes(root.path)
  try {
    const owner = await start()
    owner.child.send({ type: "start" })
    const { sessionID, notificationID } = await owner.next("started")
    if (!sessionID || !notificationID) throw new Error("The owner did not start its work")
    using database = new Database(databasePath)
    await waitForRunningTool(database)
    owner.child.kill("SIGKILL")
    await owner.child.exited

    const keys = [`session:${sessionID}`, `job:${notificationID}`]
    const setExpiry = (expiry: number) =>
      database.run("UPDATE execution_lease SET expires_at = ? WHERE key IN (?, ?)", [expiry, ...keys]).changes
    // Keep the orphaned leases current through replacement startup and its first sweep.
    expect(setExpiry(Date.now() + 60_000)).toBe(2)
    const replacement = await start()
    replacement.child.send({ type: "run-recovery" })
    await replacement.next("swept")
    replacement.child.send({ type: "read", sessionID })
    expect(await replacement.next("history")).toMatchObject({ restarts: 0, requests: 0, tools: ["running"] })
    const job = () => database.query("SELECT status FROM job WHERE notification_id = ?").get(notificationID)
    expect(job()).toEqual({ status: "running" })

    expect(setExpiry(0)).toBe(2)
    replacement.child.send({ type: "advance-sweep" })
    await replacement.next("swept")
    await replacement.next("model")
    replacement.child.send({ type: "finish", sessionID })
    await replacement.next("finished")
    replacement.child.send({ type: "read", sessionID })
    expect(await replacement.next("history")).toMatchObject({
      restarts: 1,
      requests: 1,
      tools: ["error"],
      outcome: "succeeded",
    })
    expect(job()).toBeNull()
  } finally {
    await close()
  }
}, 60_000)

test("restart recovery keeps an open Code Mode worker between turns and abandons it after owner death", async () => {
  await using root = await tmpdir()
  await Bun.write(join(root.path, "opencode.json"), JSON.stringify({ experimental: { codemode_agents: true } }))
  const { databasePath, start, close } = processes(root.path)
  try {
    const owner = await start()
    owner.child.send({ type: "start-worker" })
    const { sessionID, parentID, childID, notificationID } = await owner.next("worker-started")
    if (!sessionID || !parentID || !childID || !notificationID) throw new Error("The worker did not start")
    const peer = await start()
    using db = new Database(databasePath)
    const state = (id: string) => db.query("SELECT doorbell, time_suspended FROM session_v2 WHERE id = ?").get(id)
    const job = () => db.query("SELECT status FROM job WHERE notification_id = ?").get(notificationID)
    const worker = state(sessionID)
    const child = state(childID)
    expect(worker).toEqual({ doorbell: 1, time_suspended: null })
    expect(child).toMatchObject({ time_suspended: expect.any(Number) })
    expect(job()).toEqual({ status: "running" })

    // A pending job whose own lease has expired is still protected by the open worker.
    db.run("UPDATE execution_lease SET expires_at = 0 WHERE key = ?", [`job:${notificationID}`])
    peer.child.send({ type: "recover" })
    await peer.next("recovered")
    expect(state(sessionID)).toEqual(worker)
    expect(state(childID)).toEqual(child)
    expect(job()).toEqual({ status: "running" })

    peer.child.send({ type: "start-worker", sessionID: parentID })
    const sibling = await peer.next("worker-started")
    if (!sibling.sessionID || !sibling.childID || !sibling.notificationID) throw new Error("The sibling did not start")
    const siblingState = state(sibling.sessionID)
    const siblingChild = state(sibling.childID)
    owner.child.kill("SIGKILL")
    await owner.child.exited
    db.run("UPDATE execution_lease SET expires_at = 0 WHERE key = ?", [`worker:${sessionID}`])
    peer.child.send({ type: "recover" })
    await peer.next("recovered")
    expect(state(sessionID)).toEqual({ doorbell: 0, time_suspended: null })
    expect(state(childID)).toEqual({ doorbell: 0, time_suspended: null })
    expect(job()).toBeNull()
    expect(
      db
        .query("SELECT json_extract(metadata, '$.codemodeAgent.closed') AS closed FROM session_v2 WHERE id = ?")
        .get(sessionID),
    ).toEqual({ closed: 1 })
    expect(state(sibling.sessionID)).toEqual(siblingState)
    expect(state(sibling.childID)).toEqual(siblingChild)
    expect(db.query("SELECT status FROM job WHERE notification_id = ?").get(sibling.notificationID)).toEqual({
      status: "running",
    })
    peer.child.send({ type: "read", sessionID })
    expect(await peer.next("history")).toMatchObject({ requests: 1 })
  } finally {
    await close()
  }
}, 60_000)

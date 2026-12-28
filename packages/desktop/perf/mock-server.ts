// Lightweight deterministic Bun HTTP + SSE server implementing the minimal OpenCode v2 API for
// `streaming.bench.ts` (and compatible with `launch.bench.ts`'s `OPENCODE_LAUNCH_FIXTURE` CLI).
//
// Never listens on port 4096 (the desktop app's default address). Enforces HTTP Basic auth
// (`opencode:<OPENCODE_SERVER_PASSWORD>`) whenever `OPENCODE_SERVER_PASSWORD` is set.
import { timingSafeEqual } from "node:crypto"
import { tmpdir } from "node:os"

import { BUSY_ACTIVE_SESSION_ID, generateBusyFixture } from "./busy-fixture"

interface StreamRequest {
  sessionID?: string
  bytes?: number
  chunkBytes?: number
  intervalMs?: number
  wait?: boolean
}

function argValue(name: string): string | undefined {
  const idx = process.argv.indexOf(name)
  return idx >= 0 ? process.argv[idx + 1] : undefined
}

function hasFlag(name: string): boolean {
  return process.argv.includes(name)
}

const port = Number(argValue("--port") ?? process.env.PORT ?? "0")
if (!Number.isInteger(port) || port <= 0 || port > 65_535) {
  console.error("usage: bun mock-server.ts --port <port> [--host 127.0.0.1] [--autostart]")
  process.exit(2)
}
if (port === 4096) {
  console.error("refusing to listen on port 4096 (reserved for the app's own default server)")
  process.exit(2)
}

const rawHost = (argValue("--host") ?? "127.0.0.1").trim()
if (!isLoopbackHost(rawHost)) {
  console.error(`refusing to bind non-loopback host "${rawHost}" (allowed: 127.0.0.1, ::1, localhost)`)
  process.exit(2)
}
const host = rawHost === "[::1]" ? "::1" : rawHost
const autostart = hasFlag("--autostart")
const password = process.env.OPENCODE_SERVER_PASSWORD ?? ""
const expectedAuthBuf = password
  ? Buffer.from(`Basic ${Buffer.from(`opencode:${password}`).toString("base64")}`, "utf8")
  : null
const urlHost = host.includes(":") ? `[${host}]` : host
const baseUrl = `http://${urlHost}:${port}`

function isLoopbackHost(value: string): boolean {
  const lower = value.toLowerCase()
  return lower === "127.0.0.1" || lower === "::1" || lower === "[::1]" || lower === "localhost"
}

const optMessages = argValue("--messages") ? Number(argValue("--messages")) : 40
const optSessions = argValue("--sessions") ? Number(argValue("--sessions")) : 0
const optProjects = argValue("--projects") ? Number(argValue("--projects")) : 0

const fixture = generateBusyFixture({
  activeTurns: Math.max(8, Math.min(400, optMessages)),
  secondaryTurns: 12,
  extraTabs: 0,
  subagents: 12,
})

const projects = fixture.projects.map((p) => ({ ...p }))
while (projects.length < optProjects) {
  const idx = projects.length + 1
  projects.push({
    id: `proj_mock_${String(idx).padStart(6, "0")}`,
    canonical: `/Users/demo/code/repo-${idx}`,
    vcs: "git",
    sandboxes: [],
  })
}

const initialSessions = fixture.sessions.map((s) => ({ ...s }))
const defaultProject = projects[0] ?? { id: "6c756d656e000000", canonical: "/Users/demo/code/lumen" }
while (initialSessions.length < optSessions) {
  const idx = initialSessions.length + 1
  initialSessions.push({
    id: `ses_mock_${String(idx).padStart(19, "0")}`,
    projectID: defaultProject.id,
    agent: "build",
    model: { id: "example", providerID: "example", variant: "high" },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: fixture.now - idx * 1000, updated: fixture.now - idx * 1000, idle: fixture.now - idx * 1000, viewed: fixture.now - idx * 1000 },
    title: `Mock session ${idx}`,
    location: { directory: defaultProject.canonical },
  })
}

let sessions = structuredClone(initialSessions)
let messagesBySession: Record<string, Array<Record<string, unknown>>> = structuredClone(fixture.messages)
let activeIds = new Set<string>()
const firstStreamedBySession = new Map<string, string>()
let streamSeq = 0
let streamsCompleted = 0
let activeStreamAbort: AbortController | null = null
let autostartTriggered = false

const primarySessionId = fixture.open || BUSY_ACTIVE_SESSION_ID
const childSessionIds = initialSessions.filter((s) => s.parentID === primarySessionId).map((s) => s.id)
const primaryModel = fixture.models[0] ?? { id: "example", provider: "example" }

const encoder = new TextEncoder()
const sseClients = new Set<ReadableStreamDefaultController<Uint8Array>>()

function buildStreamingPayload(targetBytes: number): { reasoning: string; text: string } {
  const reasoning = [
    "Tracing the reconnect watchdog and batched SSE delta delivery path.",
    "Checking whether partial markdown lines stay stable at 120 Hz without repeated allocations — and verifying `·`-separated labels render cleanly…",
  ].join(" ")

  const block = [
    "### Stream pass · Ran 3 commands · Read 5 files",
    "",
    "The incremental parser buffers incomplete fences and flushes clean paragraphs — keeping ‘inline’ quotes, **bold** emphasis, and `code` spans steady across chunks…",
    "",
    "```rust",
    "pub fn flush_batch(pending: &mut Vec<String>, limit: usize) -> usize {",
    "    let take = pending.len().min(limit);",
    "    pending.drain(..take);",
    "    take",
    "}",
    "```",
    "",
    "| Metric | Target | Observed |",
    "| --- | ---: | ---: |",
    "| Frame p95 | 8.3 ms | 4.1 ms |",
    "| Dropped | 0.0% | 0.0% |",
    "| Wakes | low | steady |",
    "",
  ].join("\n")

  const repeats = Math.max(1, Math.ceil(targetBytes / Buffer.byteLength(block, "utf8")))
  const full = Array.from({ length: repeats }, (_, i) => `#### Section ${i + 1}\n\n${block}`).join("\n")
  return { reasoning, text: sliceUtf8ByBytes(full, targetBytes) }
}

function sliceUtf8ByBytes(text: string, maxBytes: number): string {
  const buf = Buffer.from(text, "utf8")
  if (buf.length <= maxBytes) return text
  let end = maxBytes
  while (end > 0 && (buf[end]! & 0xc0) === 0x80) end--
  return buf.subarray(0, end).toString("utf8")
}

function* chunkUtf8ByBytes(text: string, chunkBytes: number): Generator<string> {
  const buf = Buffer.from(text, "utf8")
  let off = 0
  while (off < buf.length) {
    let end = Math.min(buf.length, off + chunkBytes)
    if (end < buf.length) {
      while (end > off && (buf[end]! & 0xc0) === 0x80) end--
      if (end === off) {
        end = Math.min(buf.length, off + 1)
        while (end < buf.length && (buf[end]! & 0xc0) === 0x80) end++
      }
    }
    yield buf.subarray(off, end).toString("utf8")
    off = end
  }
}

function broadcast(event: { type: string; data: Record<string, unknown> }): void {
  const frame = encoder.encode(`data: ${JSON.stringify(event)}\n\n`)
  for (const client of sseClients) {
    try {
      client.enqueue(frame)
    } catch {
      sseClients.delete(client)
    }
  }
}

function cancelActiveStream(): void {
  if (!activeStreamAbort) return
  activeStreamAbort.abort()
  activeStreamAbort = null
  activeIds.clear()
}

async function runDeterministicStream(req: StreamRequest): Promise<{ messageID: string; bytes: number }> {
  cancelActiveStream()
  const controller = new AbortController()
  activeStreamAbort = controller

  const sessionID = req.sessionID ?? primarySessionId
  const targetBytes = Math.max(1024, Math.min(256 * 1024, req.bytes ?? 51_200))
  const chunkBytes = Math.max(16, Math.min(4096, req.chunkBytes ?? 128))
  const intervalMs = Math.max(0, Math.min(100, req.intervalMs ?? 8))

  streamSeq++
  const messageID = `msg_stream_${String(streamSeq).padStart(8, "0")}bench00`
  if (!firstStreamedBySession.has(sessionID)) firstStreamedBySession.set(sessionID, messageID)
  const payload = buildStreamingPayload(targetBytes)
  const startedAt = Date.now()
  activeIds.add(sessionID)

  broadcast({ type: "session.execution.started", data: { sessionID, assistantMessageID: messageID } })
  broadcast({
    type: "session.step.started",
    data: {
      sessionID,
      assistantMessageID: messageID,
      agent: "build",
      model: { id: primaryModel.id, providerID: primaryModel.provider },
    },
  })

  broadcast({ type: "session.reasoning.started", data: { sessionID, assistantMessageID: messageID, ordinal: 0 } })
  let reasoningSent = 0
  for (const delta of chunkUtf8ByBytes(payload.reasoning, chunkBytes)) {
    if (controller.signal.aborted) return { messageID, bytes: reasoningSent }
    reasoningSent += Buffer.byteLength(delta, "utf8")
    broadcast({
      type: "session.reasoning.delta",
      data: { sessionID, assistantMessageID: messageID, ordinal: 0, delta },
    })
    if (intervalMs > 0) await Bun.sleep(intervalMs)
  }
  broadcast({ type: "session.reasoning.ended", data: { sessionID, assistantMessageID: messageID, ordinal: 0, text: payload.reasoning } })

  broadcast({ type: "session.text.started", data: { sessionID, assistantMessageID: messageID, ordinal: 1 } })
  let sent = 0
  let tick = 0
  for (const delta of chunkUtf8ByBytes(payload.text, chunkBytes)) {
    if (controller.signal.aborted) return { messageID, bytes: sent }
    sent += Buffer.byteLength(delta, "utf8")
    tick++
    broadcast({
      type: "session.text.delta",
      data: { sessionID, assistantMessageID: messageID, ordinal: 1, delta },
    })

    // Periodic `session.usage.updated` (strict schema: only sessionID, cost, tokens).
    if (tick % 16 === 0) {
      broadcast({
        type: "session.usage.updated",
        data: {
          sessionID,
          cost: Number((0.02 + tick * 0.0005).toFixed(4)),
          tokens: {
            input: 240,
            output: tick * 24,
            reasoning: 96,
            cache: { read: 28000, write: 640 },
          },
        },
      })
    }

    // Periodic subagent child tick to exercise sidebar/subagent row updates.
    if (tick % 24 === 0 && childSessionIds.length > 0) {
      const childId = childSessionIds[Math.floor(tick / 24) % childSessionIds.length]!
      const child = sessions.find((s) => s.id === childId)
      if (child) {
        child.time.updated = Date.now()
        broadcast({
          type: "session.updated",
          data: {
            sessionID: childId,
            info: {
              id: childId,
              parentID: primarySessionId,
              title: child.title,
              time: child.time,
            },
          },
        })
      }
    }

    if (intervalMs > 0) await Bun.sleep(intervalMs)
  }

  broadcast({ type: "session.text.ended", data: { sessionID, assistantMessageID: messageID, ordinal: 1, text: payload.text } })
  broadcast({
    type: "session.step.ended",
    data: {
      sessionID,
      assistantMessageID: messageID,
      finish: "stop",
      cost: 0.18,
      tokens: { input: 240, output: tick * 24, reasoning: 96, cache: { read: 28000, write: 640 } },
    },
  })
  broadcast({ type: "session.execution.succeeded", data: { sessionID, assistantMessageID: messageID } })

  const list = messagesBySession[sessionID] ?? []
  list.push({
    id: messageID,
    type: "assistant",
    agent: "build",
    model: { id: primaryModel.id, providerID: primaryModel.provider },
    content: [
      { type: "reasoning", text: payload.reasoning, time: { created: startedAt, completed: startedAt + 50 } },
      { type: "text", text: payload.text },
    ],
    time: { created: startedAt, firstToken: startedAt + 20, streamed: Date.now(), completed: Date.now() },
    finish: "stop",
    cost: 0.18,
    tokens: { input: 240, output: tick * 24, reasoning: 96, cache: { read: 28000, write: 640 } },
  })
  messagesBySession[sessionID] = list

  activeIds.delete(sessionID)
  if (activeStreamAbort === controller) activeStreamAbort = null
  streamsCompleted++
  return { messageID, bytes: sent }
}

function isAuthorized(req: Request, pathname: string): boolean {
  if (pathname === "/__bench/health") return true
  if (!expectedAuthBuf) return true
  const actual = req.headers.get("authorization")
  if (actual === null) return false
  const actualBuf = Buffer.from(actual, "utf8")
  if (actualBuf.length !== expectedAuthBuf.length) return false
  return timingSafeEqual(actualBuf, expectedAuthBuf)
}

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json; charset=utf-8" },
  })
}

function parseNonNegInt(raw: string | null, fallback: number): number {
  if (raw === null || raw.trim() === "") return fallback
  const n = Number(raw)
  return Number.isFinite(n) && n >= 0 ? Math.floor(n) : fallback
}

function paginate<T>(items: T[], url: URL): { data: T[]; cursor: { next: string | null } } {
  const order = url.searchParams.get("order") === "asc" ? "asc" : "desc"
  const limit = Math.max(1, Math.min(2000, parseNonNegInt(url.searchParams.get("limit"), 200)))
  const offset = Math.min(items.length, parseNonNegInt(url.searchParams.get("cursor"), 0))
  const ordered = order === "asc" ? items : [...items].reverse()
  const slice = ordered.slice(offset, offset + limit)
  const next = offset + limit < ordered.length ? String(offset + limit) : null
  return { data: slice, cursor: { next } }
}

const server = Bun.serve({
  hostname: host,
  port,
  idleTimeout: 0,
  async fetch(req) {
    const url = new URL(req.url)
    const pathname = url.pathname

    if (!isAuthorized(req, pathname)) {
      return new Response("Unauthorized", {
        status: 401,
        headers: { "www-authenticate": 'Basic realm="opencode"' },
      })
    }

    if (pathname === "/__bench/health") return json({ ok: true })
    if (pathname === "/__bench/status") {
      return json({
        clients: sseClients.size,
        streaming: activeStreamAbort !== null,
        streamsCompleted,
        sessionID: primarySessionId,
      })
    }
    if (pathname === "/__bench/reset" && req.method === "POST") {
      cancelActiveStream()
      const toRevert = [...firstStreamedBySession.entries()]
      firstStreamedBySession.clear()
      sessions = structuredClone(initialSessions)
      messagesBySession = structuredClone(fixture.messages)
      // Emit `session.revert.committed` so the desktop app truncates streamed messages in place
      // (`opencode-kit/src/model/transcript.rs`) instead of accumulating 50 KB per iteration.
      for (const [sessionID, to] of toRevert) {
        broadcast({ type: "session.revert.committed", data: { sessionID, to } })
      }
      return json({ ok: true, reverted: toRevert.length })
    }
    if (pathname === "/__bench/stream" && req.method === "POST") {
      const body = (await req.json().catch(() => ({}))) as StreamRequest
      const promise = runDeterministicStream(body)
      if (body.wait === false) return json({ ok: true, started: true })
      const result = await promise
      return json({ ok: true, ...result })
    }

    if (pathname === "/api/info") {
      return json({
        version: "2.6.0-bench",
        pid: process.pid,
        hostname: "localhost",
        urls: [baseUrl],
        paths: { tmp: tmpdir() },
        capabilities: { persistentPty: false },
      })
    }
    if (pathname === "/api/project") return json({ data: projects })
    if (pathname === "/api/session/active") return json({ data: [...activeIds] })
    if (pathname === "/api/session" && req.method === "GET") {
      const parentParam = url.searchParams.get("parentID")
      const filtered = parentParam === "null"
        ? sessions.filter((s) => !s.parentID)
        : parentParam
          ? sessions.filter((s) => s.parentID === parentParam)
          : sessions
      return json(paginate(filtered, url))
    }

    const msgMatch = pathname.match(/^\/api\/session\/([^/]+)\/message(?:\/([^/]+))?$/)
    if (msgMatch && req.method === "GET") {
      const sid = decodeURIComponent(msgMatch[1]!)
      const list = messagesBySession[sid] ?? []
      if (msgMatch[2]) {
        const mid = decodeURIComponent(msgMatch[2])
        const found = list.find((m) => m.id === mid)
        return found ? json({ data: found }) : json({ error: "not found" }, 404)
      }
      return json(paginate(list, url))
    }

    const subMatch = pathname.match(/^\/api\/session\/([^/]+)\/(permission|question|view|prompt|interrupt)$/)
    if (subMatch) {
      const sid = decodeURIComponent(subMatch[1]!)
      const kind = subMatch[2]
      if (kind === "permission" || kind === "question") return json({ data: [] })
      if (kind === "view" && req.method === "POST") return json({ ok: true })
      if (kind === "interrupt" && req.method === "POST") {
        cancelActiveStream()
        return json({ interrupted: true })
      }
      if (kind === "prompt" && req.method === "POST") {
        const body = (await req.json().catch(() => ({}))) as { text?: string }
        const id = `msg_user_${Date.now()}`
        const list = messagesBySession[sid] ?? []
        list.push({ id, type: "user", text: body.text ?? "", time: { created: Date.now() } })
        messagesBySession[sid] = list
        return json({ data: { id } })
      }
    }

    const sesMatch = pathname.match(/^\/api\/session\/([^/]+)$/)
    if (sesMatch) {
      const sid = decodeURIComponent(sesMatch[1]!)
      const found = sessions.find((s) => s.id === sid)
      if (!found) return json({ error: "not found" }, 404)
      return json({ data: found })
    }

    if (pathname === "/api/event" && req.method === "GET") {
      let clientCtrl: ReadableStreamDefaultController<Uint8Array> | null = null
      const stream = new ReadableStream<Uint8Array>({
        start(ctrl) {
          clientCtrl = ctrl
          sseClients.add(ctrl)
          ctrl.enqueue(encoder.encode('data: {"type":"server.heartbeat","data":{}}\n\n'))
          if (autostart && !autostartTriggered) {
            autostartTriggered = true
            queueMicrotask(() => {
              void runDeterministicStream({ sessionID: primarySessionId, bytes: 51_200, chunkBytes: 128, intervalMs: 8 })
            })
          }
        },
        cancel() {
          if (clientCtrl) sseClients.delete(clientCtrl)
        },
      })
      return new Response(stream, {
        status: 200,
        headers: {
          "content-type": "text/event-stream; charset=utf-8",
          "cache-control": "no-cache",
          connection: "keep-alive",
        },
      })
    }

    if (pathname === "/api/agent") return json({ data: fixture.agent_list ?? [] })
    if (pathname === "/api/model") return json({ data: fixture.models ?? [] })
    if (pathname === "/api/command") return json({ data: fixture.commands ?? [] })
    if (pathname === "/api/skill") return json({ data: fixture.skills ?? [] })
    if (pathname === "/api/provider" || pathname === "/api/plugin" || pathname === "/api/worktree" || pathname === "/api/integration" || pathname === "/api/vcs/branch") {
      return json({ data: [] })
    }
    if (pathname === "/api/config") return json({ data: {} })
    if (pathname === "/api/vcs") return json({ data: { current: "dev", default: "dev" } })
    if (pathname === "/api/location") return json({ data: { directory: defaultProject.canonical, vcs: "git" } })

    return json({ error: `unhandled route ${pathname}` }, 404)
  },
})

const heartbeat = setInterval(() => {
  if (sseClients.size > 0) broadcast({ type: "server.heartbeat", data: {} })
}, 15_000)

function shutdown(): void {
  clearInterval(heartbeat)
  cancelActiveStream()
  for (const client of sseClients) {
    try {
      client.close()
    } catch {
      // Already closed.
    }
  }
  sseClients.clear()
  server.stop(true)
  process.exit(0)
}

process.on("SIGINT", shutdown)
process.on("SIGTERM", shutdown)
console.log(`mock-server listening on ${baseUrl}`)

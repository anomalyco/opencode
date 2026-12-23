// Measures live SSE streaming of a deterministic 50 KB assistant reply (markdown, fenced code
// blocks, GFM tables, reasoning block) plus periodic `session.usage.updated` and subagent child
// updates against the real desktop binary via `native("opencode-rune")`.
//
// Starts `perf/mock-server.ts` in Strobe's isolated `fixture()` process (so mock server CPU stays
// separate in `cpu.fixture`, never polluting `ui.cpu`). Never uses port 4096.
//
//   strobe bench perf/streaming.bench.ts --base exe:<old>/opencode-desktop.exe --head exe:<new>/opencode-desktop.exe
//   strobe bench perf/streaming.bench.ts --head exe:<exe> --check
import { bench, fixture, native } from "@hona/strobe"

import { BUSY_ACTIVE_SESSION_ID } from "./busy-fixture"

const BENCH_PASSWORD = "parity-harness"
const AUTH_HEADER = `Basic ${Buffer.from(`opencode:${BENCH_PASSWORD}`).toString("base64")}`

async function waitForSseClient(baseUrl: string, timeoutMs: number): Promise<void> {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    const res = await fetch(`${baseUrl}/__bench/status`, {
      headers: { authorization: AUTH_HEADER },
      signal: AbortSignal.timeout(2000),
    }).catch(() => null)
    if (res?.ok) {
      const data = (await res.json()) as { clients?: number }
      if ((data.clients ?? 0) >= 1) return
    }
    await Bun.sleep(100)
  }
  throw new Error(`desktop app did not connect to ${baseUrl}/api/event within ${timeoutMs} ms`)
}

export default bench({
  // `fixture()` runs in the bench file's directory (`packages/desktop/perf`).
  fixture: fixture("bun run mock-server.ts --port {port}", {
    ready: "http://127.0.0.1:{port}/__bench/health",
    timeout: 15_000,
    env: {
      OPENCODE_SERVER_PASSWORD: BENCH_PASSWORD,
    },
  }),
  targets: {
    desktop: native("opencode-rune", {
      name: "OpenCode (Rune), live streaming",
      output: true,
      viewport: { width: 1280, height: 820 },
      args: ["--server", "{fixture.url}", "--session", BUSY_ACTIVE_SESSION_ID],
      env: {
        OPENCODE_SERVER_PASSWORD: BENCH_PASSWORD,
        OPENCODE_RUNE_HOLD_UPDATER_DORMANT: "1",
        RUNE_PERF_WARN: "0",
      },
    }),
  },
  async setup(ctx) {
    if (!ctx.fixture) throw new Error("streaming benchmark requires the mock-server fixture")
    await ctx.waitForLine(/launch-mark (?:content\.live|input\.ready)\b/, {
      in: "output",
      since: "launch",
      timeout: 30_000,
    })
    await waitForSseClient(ctx.fixture.url, 15_000)
    await ctx.page.idle()
  },
  cases: {
    "stream-50kb": {
      primary: "ui.cpu",
      hero: true,
      timeout: 90_000,
      metrics: ["frames.dropped.pct", "frames.interval.p95", "memory.app.host", "cpu.wakes", "cpu.work"],
      run: async (ctx) => {
        if (!ctx.fixture) throw new Error("missing fixture")
        const res = await fetch(`${ctx.fixture.url}/__bench/stream`, {
          method: "POST",
          headers: {
            authorization: AUTH_HEADER,
            "content-type": "application/json",
          },
          body: JSON.stringify({
            sessionID: BUSY_ACTIVE_SESSION_ID,
            bytes: 51_200,
            chunkBytes: 128,
            intervalMs: 8,
            wait: true,
          }),
        })
        if (!res.ok) throw new Error(`mock-server /__bench/stream failed (${res.status})`)
        await ctx.page.wait(150)
      },
      reset: async (ctx) => {
        if (!ctx.fixture) return
        // `/__bench/reset` broadcasts `session.revert.committed` so the app drops the streamed
        // 50 KB reply between runs rather than growing the transcript across a block.
        const res = await fetch(`${ctx.fixture.url}/__bench/reset`, {
          method: "POST",
          headers: { authorization: AUTH_HEADER },
        })
        if (!res.ok) throw new Error(`mock-server /__bench/reset failed (${res.status})`)
        await ctx.page.wait(150)
        await ctx.page.idle()
      },
    },
  },
})

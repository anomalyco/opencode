import { NodeFileSystem } from "@effect/platform-node"
import { Global } from "@opencode/util/global"
import { renderUnicodeCompact } from "@opencode/util/qr"
import { describe, expect, test } from "bun:test"
import { Effect, Option } from "effect"
import fs from "node:fs/promises"
import os, { EOL } from "node:os"
import path from "node:path"
import { Server, Standalone } from "../src/commands/commands"
import pairHandler, { formatPairOutput, formatWorkerJoinHint, remoteWarning } from "../src/commands/handlers/pair"
import { ServiceConfig } from "../src/services/service-config"
import { OPENCODE_VERSION } from "../src/version"

describe("formatPairOutput", () => {
  test("legacy code omits QR on loopback-only URLs and does not print code line (even for 22-char base64url)", () => {
    const code = "ABEiM0RVZneImaq7zN3u_w"
    const out = formatPairOutput({
      urls: ["http://127.0.0.1:4096", "http://[::1]:4096/"],
      code,
      expiresIn: 600,
    })
    expect(out).toBe(
      [
        "",
        "  Open a link to connect. Links work once and expire in 10 minutes.",
        "",
        `  http://127.0.0.1:4096/auth/connect/${code}`,
        `  http://[::1]:4096/auth/connect/${code}`,
        "",
      ].join(EOL) + EOL,
    )
  })

  test("device pairing code on loopback-only server shows links, QR with loopback URLs, and pairing code below QR", () => {
    const code = "ABEiM0RVZneImaq7zN3u_w"
    const urls = ["http://127.0.0.1:4096", "http://[::1]:4096"]
    const out = formatPairOutput({ urls, code, expiresIn: 300, devices: true })
    const expectedQr = renderUnicodeCompact(JSON.stringify({ code, urls }), { border: 2 })
      .split("\n")
      .map((line) => "  " + line)
      .join(EOL)

    expect(out).toBe(
      [
        "",
        "  Open a link to connect. Links work once and expire in 5 minutes.",
        "",
        `  http://127.0.0.1:4096/auth/connect/${code}`,
        `  http://[::1]:4096/auth/connect/${code}`,
        "",
        expectedQr,
        "",
        `  ${code}`,
        "",
      ].join(EOL) + EOL,
    )
  })

  test("device pairing code with reachable LAN URLs puts only non-loopback URLs in QR and prints pairing code below QR", () => {
    const code = "ABEiM0RVZneImaq7zN3u_w"
    const urls = ["http://127.0.0.1:4096", "http://192.168.1.20:4096", "https://example.com"]
    const out = formatPairOutput({ urls, code, expiresIn: 300, devices: true })
    const expectedQr = renderUnicodeCompact(
      JSON.stringify({ code, urls: ["http://192.168.1.20:4096", "https://example.com"] }),
      { border: 2 },
    )
      .split("\n")
      .map((line) => "  " + line)
      .join(EOL)

    expect(out).toContain(`  http://127.0.0.1:4096/auth/connect/${code}`)
    expect(out).toContain(`  http://192.168.1.20:4096/auth/connect/${code}`)
    expect(out).toContain(`  https://example.com/auth/connect/${code}`)
    expect(out).toContain(expectedQr)
    expect(out.endsWith(`${EOL}${EOL}  ${code}${EOL}${EOL}`)).toBe(true)
  })

  test("device pairing code with no URLs still emits QR, placeholder, and pairing code", () => {
    const code = "ABEiM0RVZneImaq7zN3u_w"
    const out = formatPairOutput({ urls: [], code, expiresIn: 300, devices: true })
    const expectedQr = renderUnicodeCompact(JSON.stringify({ code }), { border: 2 })
      .split("\n")
      .map((line) => "  " + line)
      .join(EOL)
    expect(out).toBe(
      [
        "",
        "  Open a link to connect. Links work once and expire in 5 minutes.",
        "",
        "  (no server URLs)",
        "",
        expectedQr,
        "",
        `  ${code}`,
        "",
      ].join(EOL) + EOL,
    )
  })

  test("QR payload omits default or empty relays and includes custom relays", () => {
    const code = "ABEiM0RVZneImaq7zN3u_w"
    const urls = ["http://127.0.0.1:4096"]
    const qr = (payload: unknown) =>
      renderUnicodeCompact(JSON.stringify(payload), { border: 2 })
        .split("\n")
        .map((line) => "  " + line)
        .join(EOL)

    const withoutRelays = formatPairOutput({ urls, code, expiresIn: 300, devices: true })
    expect(formatPairOutput({ urls, code, expiresIn: 300, devices: true, relays: [] })).toBe(withoutRelays)
    expect(formatPairOutput({ urls, code, expiresIn: 300, devices: true, relays: ["wss://p2p.anoma.ly/ws"] })).toBe(
      withoutRelays,
    )
    expect(formatPairOutput({ urls, code, expiresIn: 300, devices: true, relays: [" wss://p2p.anoma.ly/ws/ "] })).toBe(
      withoutRelays,
    )

    const custom = ["wss://relay.example.com/ws"]
    const customOut = formatPairOutput({ urls, code, expiresIn: 300, devices: true, relays: custom })
    expect(customOut).toContain(qr({ code, urls, relays: custom }))
    expect(customOut).not.toBe(withoutRelays)

    const multi = ["wss://p2p.anoma.ly/ws", "ws://10.0.0.2:8080/ws"]
    expect(formatPairOutput({ urls, code, expiresIn: 300, devices: true, relays: multi })).toContain(
      qr({ code, urls, relays: multi }),
    )

    // When p2pPairing is false, omit relays from QR JSON even if custom relays are configured.
    const remoteUrls = ["https://remote.example"]
    expect(formatPairOutput({ urls: remoteUrls, code, expiresIn: 300, devices: false, relays: custom })).toContain(
      qr({ code, urls: remoteUrls }),
    )
  })

  test("formatWorkerJoinHint includes --relay for custom relays and --server when p2pPairing is false", () => {
    const code = "ABEiM0RVZneImaq7zN3u_w"
    expect(
      formatWorkerJoinHint(code, {
        urls: ["https://remote.example"],
        experimental: { devices: { p2pPairing: true, relays: ["wss://p2p.anoma.ly/ws"] } },
      }),
    ).toBeUndefined()
    expect(
      formatWorkerJoinHint(code, {
        urls: ["https://remote.example"],
        experimental: { devices: { p2pPairing: true, relays: ["wss://relay.example.com/ws"] } },
      }),
    ).toBe(`opencode-link join --relay 'wss://relay.example.com/ws' -- ${code}`)
    expect(
      formatWorkerJoinHint(code, {
        urls: ["http://127.0.0.1:4096", "https://remote.example/"],
        experimental: { devices: { p2pPairing: false, relays: ["wss://relay.example.com/ws"] } },
      }),
    ).toBe(`opencode-link join --server 'https://remote.example' -- ${code}`)
    expect(
      formatWorkerJoinHint(code, {
        urls: ["http://127.0.0.1:4096"],
        experimental: { devices: { p2pPairing: false } },
      }),
    ).toBeUndefined()
  })

  test("remoteWarning mentions paired devices and server password", () => {
    expect(remoteWarning).toContain("paired devices and your server password")
    expect(remoteWarning).not.toContain("requires your server password.")
  })
})

describe("link --server and --standalone without --name", () => {
  const baseInput = { name: Option.none(), url: Option.none(), remote: false, yes: false }

  const runPair = async (
    root: string,
    input: typeof baseInput,
    flags: { readonly server?: string; readonly standalone?: boolean },
  ) =>
    Effect.runPromise(
      pairHandler(input).pipe(
        Effect.scoped,
        Effect.provideService(Server, Option.fromUndefinedOr(flags.server)),
        Effect.provideService(Standalone, flags.standalone ?? false),
        Effect.provide(Global.layerWith({ config: path.join(root, "config"), state: path.join(root, "state") })),
        Effect.provide(NodeFileSystem.layer),
      ),
    )

  test("rejects --standalone", async () => {
    const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-pair-standalone-"))
    try {
      await expect(runPair(root, baseInput, { standalone: true })).rejects.toThrow(
        "--standalone starts a server for this command only; pairing needs one that keeps running.",
      )
    } finally {
      await fs.rm(root, { recursive: true, force: true })
    }
  })

  test("rejects --remote combined with --server", async () => {
    const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-pair-remote-server-"))
    try {
      await expect(
        runPair(root, { ...baseInput, remote: true }, { server: "http://127.0.0.1:1" }),
      ).rejects.toThrow("--remote cannot be combined with --server")
    } finally {
      await fs.rm(root, { recursive: true, force: true })
    }
  })

  test("pairs against --server instead of the local background service", async () => {
    const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-pair-server-"))
    const requests: Array<string> = []
    const server = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch(req) {
        const url = new URL(req.url)
        requests.push(`${req.method} ${url.pathname}`)
        if (req.method === "GET" && url.pathname === "/api/info") {
          return Response.json({
            version: OPENCODE_VERSION,
            pid: process.pid,
            urls: ["https://remote.example"],
            paths: { tmp: os.tmpdir() },
            capabilities: { persistentPty: true },
            experimental: { devices: { p2pPairing: true } },
          })
        }
        if (req.method === "POST" && url.pathname === "/api/pair") {
          return Response.json({ experimental: { id: "pair_1" }, code: "ABEiM0RVZneImaq7zN3u_w", expires_in: 300 })
        }
        return new Response("not found", { status: 404 })
      },
    })
    const chunks: Array<string> = []
    const origWrite = process.stdout.write.bind(process.stdout)
    process.stdout.write = ((chunk: string | Uint8Array) => {
      chunks.push(typeof chunk === "string" ? chunk : Buffer.from(chunk).toString("utf8"))
      return true
    }) as typeof process.stdout.write
    try {
      await Effect.runPromise(
        ServiceConfig.set("disabled", "true").pipe(
          Effect.provide(Global.layerWith({ config: path.join(root, "config"), state: path.join(root, "state") })),
          Effect.provide(NodeFileSystem.layer),
        ),
      )
      await runPair(root, baseInput, { server: server.url.origin })
    } finally {
      process.stdout.write = origWrite
      await server.stop(true)
      await fs.rm(root, { recursive: true, force: true })
    }
    expect(requests).toContain("GET /api/info")
    expect(requests).toContain("POST /api/pair")
    const out = chunks.join("")
    expect(out).toContain("https://remote.example/auth/connect/ABEiM0RVZneImaq7zN3u_w")
    expect(out).toContain("  ABEiM0RVZneImaq7zN3u_w")
  })
})

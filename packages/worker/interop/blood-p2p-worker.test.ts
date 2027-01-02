/**
 * Live cross-language end-to-end test: pure-Blood `opencode-link` binary <-> Bun `@anomaly/p2p` host.
 *
 * Exercises:
 * 1. 128-bit token link pairing (`opencode-pair-token/2`, HKDF-SHA256, relay `pair_lookup`, 1-RTT `TokenReq`/`TokenResp`)
 * 2. Persistent `servers.json` + `identity.key`
 * 3. `opencode-link run` connecting over `opencode-link/1` and sending a length-prefixed `hello`
 * 4. Wire `CloseReason.Revoked` delivery -> `refused` tombstone + clean process exit + `status` check
 *
 * Run:
 *   blood build worker_app.main --release -o ./opencode-link-bin
 *   BLOOD_P2P_LIB=../blood-p2p/.build/libblood_p2p.so bun interop/blood-p2p-worker.test.ts
 */
import { spawn } from "node:child_process"
import { mkdtempSync, rmSync, readFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { bind, CloseReason } from "../../blood-p2p/sdk/ts/src/bun.ts"
import { deriveTokenLookupKey, generatePairToken, TokenPairTable, TOKEN_PAIR_PROTOCOL } from "../../blood-p2p/sdk/ts/src/pair-token.ts"
import { startMockRelay } from "../../blood-p2p/sdk/ts/src/testing.ts"

const LIB = process.env.BLOOD_P2P_LIB ?? resolve(import.meta.dir, "../../blood-p2p/.build/libblood_p2p.so")
const BIN = process.env.OPENCODE_LINK_BIN ?? resolve(import.meta.dir, "../opencode-link-bin")

const relay = startMockRelay()
const stateDir = mkdtempSync(join(tmpdir(), "blood-worker-e2e-"))
const hostSeed = new Uint8Array(32).fill(0x42)

let pairConn: Awaited<ReturnType<typeof bind>> extends never ? never : any = null
let linkConnected = false
let pairDone = false

const hostEp = await bind({
  secretKey: hostSeed,
  relayUrl: relay.url,
  stunAddr: false,
  bindHost: "127.0.0.1",
  ipv6: false,
  udp: false,
  libPath: LIB,
  acceptPool: true,
  onConnection: async (conn) => {
    const proto = conn.protocol
    if (proto === TOKEN_PAIR_PROTOCOL) {
      pairConn = conn
      const stream = await conn.acceptStream()
      if (!stream) throw new Error("no pairing stream")
      const reqFrame = await stream.read()
      if (!reqFrame) throw new Error("no TokenReq")
      const { id, req } = await table.claim(reqFrame)
      const resp = await table.respond(id, hostSeed, {
        serverSigAlg: 1,
        serverPub: hostEp.publicKey,
        deviceId: "gpu",
        assignedName: req.name,
        relayUrls: [relay.url],
        serverName: "test-home",
        ext: new Uint8Array(0),
      })
      await stream.write(resp)
      pairDone = true
    } else if (proto === "opencode-link/1") {
      const stream = await conn.acceptStream()
      if (!stream) throw new Error("no link stream")
      const first = await stream.read()
      if (!first || first.length < 5) throw new Error("missing hello frame")
      const len = new DataView(first.buffer, first.byteOffset, 4).getUint32(0, false)
      const hello = JSON.parse(new TextDecoder().decode(first.subarray(4, 4 + len)))
      if (hello.type !== "hello" || hello.protocol !== 5) throw new Error(`bad hello: ${JSON.stringify(hello)}`)
      linkConnected = true
      conn.abort(CloseReason.Revoked, { lingerMs: 200 })
    }
  },
})

const code = generatePairToken()
const lk = await deriveTokenLookupKey(code)
const table = new TokenPairTable(4)
await table.insert(lk)
await hostEp.signal.pairPublish({ lookupKey: lk.lookupSeed, seq: 1, status: "open", ttlSecs: 300 })

const runBin = (args: string[], timeoutMs = 10000) =>
  new Promise<{ code: number | null; stdout: string; stderr: string }>((resolveP, rejectP) => {
    const p = spawn(BIN, args, { stdio: ["ignore", "pipe", "pipe"] })
    let stdout = "", stderr = ""
    p.stdout.on("data", d => (stdout += d))
    p.stderr.on("data", d => (stderr += d))
    const t = setTimeout(() => { p.kill("SIGKILL"); rejectP(new Error(`timeout: ${stderr}`)) }, timeoutMs)
    p.on("exit", c => { clearTimeout(t); resolveP({ code: c, stdout, stderr }) })
  })

try {
  const joinRes = await runBin(["--state", stateDir, "join", `http://127.0.0.1:4096/auth/connect/${code}`, "--no-install", "--relay", relay.url, "--name", "gpu"])
  if (joinRes.code !== 0 || !pairDone) throw new Error(`join failed: ${joinRes.stderr}`)
  pairConn?.abort(CloseReason.LocalClose)
  await new Promise(r => setTimeout(r, 150))

  const runRes = await runBin(["--state", stateDir, "run", "--no-udp"], 10000)
  const refused = readFileSync(join(stateDir, "refused"), "utf8").trim()
  const statusRes = await runBin(["--state", stateDir, "status"], 5000)
  if (!linkConnected || refused !== "removed" || !statusRes.stdout.includes("refused: removed")) {
    throw new Error(`link/revocation failed: code=${runRes.code} refused=${refused} status=${statusRes.stdout}`)
  }
  console.log("OK: live Blood opencode-link <-> Bun @anomaly/p2p E2E passed")
} finally {
  lk.wipe()
  table.wipe()
  await hostEp.close()
  relay.stop()
  rmSync(stateDir, { recursive: true, force: true })
}
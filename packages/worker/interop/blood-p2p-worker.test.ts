/**
 * Live cross-language end-to-end test: pure-Blood `opencode-worker` binary <-> Bun `@anomaly/p2p` host.
 *
 * Exercises:
 * 1. Four-word link pairing (`opencode-pair/1`, Argon2id, relay `pair_lookup`, RFC 9382 SPAKE2, `EnrollReq`/`EnrollResp`)
 * 2. Persistent `home.json` + `identity.key`
 * 3. `opencode-worker run` connecting over `opencode-link/1` + Noise XX `msg1`
 * 4. Wire `CloseReason.Revoked` delivery -> `refused` tombstone + clean process exit + `status` check
 *
 * Run:
 *   blood build worker_app.main --release -o ./opencode-worker-bin
 *   BLOOD_P2P_LIB=../blood-p2p/.build/libblood_p2p.so bun interop/blood-p2p-worker.test.ts
 */
import { spawn } from "node:child_process"
import { mkdtempSync, rmSync, readFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { bind, CloseReason } from "../../blood-p2p/sdk/ts/src/bun.ts"
import { deriveLookupKey, lookupBuckets, PairTable, PAIR_ALPN } from "../../blood-p2p/sdk/ts/src/pair.ts"
import { startMockRelay } from "../../blood-p2p/sdk/ts/src/testing.ts"

const LIB = process.env.BLOOD_P2P_LIB ?? resolve(import.meta.dir, "../../blood-p2p/.build/libblood_p2p.so")
const BIN = process.env.OPENCODE_WORKER_BIN ?? resolve(import.meta.dir, "../opencode-worker-bin")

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
    if (proto === PAIR_ALPN) {
      pairConn = conn
      const stream = await conn.acceptStream()
      if (!stream) throw new Error("no pairing stream")
      const hello = await stream.read()
      if (!hello) throw new Error("no JoinerHello")
      const now = BigInt(Date.now()) * 1_000_000n
      const { pairId, hostHello } = table.claimHello(conn.remoteKey, hello, { nowNs: now })
      await stream.write(hostHello)
      const jConf = await stream.read()
      if (!jConf) throw new Error("no JoinerConfirm")
      const hConf = table.recvConfirm(pairId, conn.remoteKey, jConf, now + 1n)
      await stream.write(hConf)
      const enrReq = await stream.read()
      if (!enrReq) throw new Error("no EnrollReq")
      const req = table.recvEnroll(pairId, conn.remoteKey, enrReq, now + 2n)
      const resp = table.sendEnrollResp(pairId, {
        serverPub: hostEp.publicKey,
        deviceId: "gpu",
        assignedName: req.name,
        relayUrls: [relay.url],
        serverName: "test-home",
        ext: new Uint8Array(0),
      }, now + 3n)
      await stream.write(resp)
      pairDone = true
    } else if (proto === "opencode-link/1") {
      const stream = await conn.acceptStream()
      if (!stream) throw new Error("no link stream")
      const msg1 = await stream.read()
      if (!msg1 || msg1.length !== 32) throw new Error("bad msg1 len")
      linkConnected = true
      conn.abort(CloseReason.Revoked, { lingerMs: 200 })
    }
  },
})

const code = "violin-garden-tiger-lamp"
const [bucket] = lookupBuckets()
const lk = deriveLookupKey(code, bucket, undefined, LIB)
const table = new PairTable(4, LIB)
table.insert({ code, lookupPub: lk.publicKey, hostPub: hostEp.publicKey, nowNs: BigInt(Date.now()) * 1_000_000n })
await hostEp.signal.pairPublish({ lookupKey: lk.seed, seq: 1, status: "open", ttlSecs: 300 })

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
  console.log("OK: live Blood opencode-worker <-> Bun @anomaly/p2p E2E passed")
} finally {
  lk.wipe()
  table.free()
  await hostEp.close()
  relay.stop()
  rmSync(stateDir, { recursive: true, force: true })
}
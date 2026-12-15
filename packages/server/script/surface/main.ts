import { Surface } from "@opencode/core/experimental/surface"
import { Effect } from "effect"
import { randomBytes, createHash, X509Certificate } from "node:crypto"
import { execFileSync } from "node:child_process"
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { isIPv4 } from "node:net"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { chromium } from "playwright-core"
import { listen } from "../../src/handlers/experimental/surface"
import { canvas } from "./canvas"
import { tab } from "./tab"
import { mac } from "./mac"

const host = process.env.SURFACE_LAN
const work = mkdtempSync(join(tmpdir(), "live-surface-"))
process.once("exit", () => rmSync(work, { recursive: true, force: true }))
const registry = new Surface.Registry()
const viewer = readFileSync(join(import.meta.dir, "viewer.html"), "utf8")
const kind = process.argv[2]
if (kind) {
  const helper = join(work, "capture")
  execFileSync("swiftc", ["-parse-as-library", join(import.meta.dir, "capture.swift"), "-o", helper])
  if (kind === "--list") {
    execFileSync(helper, [kind], { stdio: "inherit" })
    process.exit()
  }
  if ((kind !== "window" && kind !== "display") || !/^\d+$/.test(process.argv[3]))
    throw Error("Specify window or display and its numeric ID")
  registry.register(kind, kind === "window" ? "Mac window" : "Mac display", mac(helper, kind, process.argv[3]))
}
const browser = await chromium.launch({ headless: true, executablePath: process.env.BROWSER_EXECUTABLE })
registry.register("tab", "Browse · isolated tab", await tab(browser))
registry.register("canvas", "Drawing canvas", canvas())
const secret = () => randomBytes(32).toString("base64url")
const run = Effect.gen(function* () {
  const password = secret()
  const local = yield* listen(registry, password, { host: "127.0.0.1", port: 0, viewer })
  console.log("Viewer:", local)
  if (process.stdout.isTTY) console.log("Viewer secret:", password)
  else writeFileSync(join(work, "viewer-secret"), password, { mode: 0o600 })
  if (host) {
    if (!/^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(host) || !isIPv4(host))
      throw Error("Use a private LAN address")
    const key = join(work, "key.pem")
    const cert = execFileSync(
      "openssl",
      [
        "req",
        "-new",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-sha256",
        "-days",
        "1",
        "-subj",
        "/CN=Live Surface",
        "-addext",
        "subjectAltName=IP:" + host,
        "-keyout",
        key,
      ],
      { stdio: ["ignore", "pipe", "ignore"] },
    )
    const fingerprint = createHash("sha256").update(new X509Certificate(cert).raw).digest("base64")
    const password = secret()
    const origin = yield* listen(registry, password, { host, port: 0, tls: { cert, key: readFileSync(key) } })
    rmSync(key)
    const path = join(work, "surface.json")
    writeFileSync(path, JSON.stringify({ origin, fingerprint, password }), { mode: 0o600 })
    console.log("Phone:", origin, "Pairing file:", path)
  }
  return yield* Effect.never
})
const controller = new AbortController()
for (const signal of ["SIGINT", "SIGTERM"]) process.once(signal, () => controller.abort())
setTimeout(() => controller.abort(), 8 * 3600000).unref()
await Effect.runPromiseExit(Effect.scoped(run), { signal: controller.signal })
  .then((result) => {
    if (result._tag === "Failure" && !controller.signal.aborted) throw Error(String(result.cause))
  })
  .finally(() => browser.close())

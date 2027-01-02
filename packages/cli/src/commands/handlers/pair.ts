import { cancel, confirm, isCancel, log } from "@clack/prompts"
import { EOL } from "os"
import { Effect, Option, Schedule } from "effect"
import { Service } from "@opencode/client/effect/service"
import { OpenCode } from "@opencode/client/promise"
import { renderUnicodeCompact } from "@opencode/util/qr"
import { Commands, Server, Standalone } from "../commands"
import { Runtime } from "../../framework/runtime"
import { RemoteTunnel } from "../../services/remote-tunnel"
import { ServerConnection } from "../../services/server-connection"
import { ServiceConfig } from "../../services/service-config"
import { isLoopback } from "../../services/service-urls"
import { ensureDeviceClient, reportDeviceError } from "./device/common"

const DEFAULT_RELAY_URL = "wss://p2p.anoma.ly/ws"

function customRelays(relays?: ReadonlyArray<string>) {
  if (!relays) return undefined
  const cleaned = relays.map((url) => url.trim()).filter(Boolean)
  if (cleaned.length === 0) return undefined
  if (cleaned.length === 1 && cleaned[0]?.replace(/\/+$/, "") === DEFAULT_RELAY_URL) return undefined
  return cleaned
}

export function formatPairOutput(input: {
  readonly urls: ReadonlyArray<string>
  readonly code: string
  readonly expiresIn: number
  readonly devices?: boolean
  readonly relays?: ReadonlyArray<string>
}) {
  const devices = input.devices === true
  const relays = devices ? customRelays(input.relays) : undefined
  const links = input.urls.map((url) => new URL(`/auth/connect/${input.code}`, url).href)
  // Prefer reachable non-loopback URLs in the QR code so scanning devices do not dial themselves.
  // With device pairing (devices flag on), fall back to all URLs including loopback when none are non-loopback.
  const remote = input.urls.filter((url) => !isLoopback(new URL(url).hostname))
  const qrUrls = devices ? (remote.length > 0 ? remote : input.urls) : remote
  const showQr = devices || qrUrls.length > 0
  const qrPayload = showQr
    ? JSON.stringify({
        code: input.code,
        ...(qrUrls.length > 0 ? { urls: qrUrls } : {}),
        ...(relays ? { relays } : {}),
      })
    : undefined
  return (
    [
      "",
      `  Open a link to connect. Links work once and expire in ${Math.round(input.expiresIn / 60)} minutes.`,
      "",
      ...(links.length ? links.map((link) => `  ${link}`) : ["  (no server URLs)"]),
      ...(qrPayload
        ? [
            "",
            // renderUnicodeCompact separates rows with "\n" on every platform, so splitting on EOL ("\r\n" on Windows) indents only the first row.
            renderUnicodeCompact(qrPayload, {
              border: 2,
            })
              .split("\n")
              .map((line) => "  " + line)
              .join(EOL),
          ]
        : []),
      ...(devices ? ["", `  ${input.code}`] : []),
      "",
    ].join(EOL) + EOL
  )
}

function shellQuote(value: string) {
  if (/^[A-Za-z0-9_-]+$/.test(value)) return value
  return `'${value.replaceAll("'", "'\\''")}'`
}

function validRelayUrl(raw: string) {
  const trimmed = raw.trim()
  if (!trimmed || /\s/.test(trimmed) || trimmed.includes("#")) return undefined
  if (!URL.canParse(trimmed)) return undefined
  const parsed = new URL(trimmed)
  if (parsed.protocol !== "ws:" && parsed.protocol !== "wss:") return undefined
  if (parsed.username || parsed.password || !parsed.hostname) return undefined
  return trimmed
}

function validRemoteServerUrl(raw: string) {
  const trimmed = raw.trim().replace(/\/+$/, "")
  if (!trimmed || /\s/.test(trimmed) || trimmed.includes("#") || trimmed.includes("?")) return undefined
  if (!URL.canParse(trimmed)) return undefined
  const parsed = new URL(trimmed)
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return undefined
  if (parsed.username || parsed.password || !parsed.hostname || isLoopback(parsed.hostname)) return undefined
  return trimmed
}

export function formatWorkerJoinHint(
  code: string,
  info: {
    readonly urls: ReadonlyArray<string>
    readonly experimental?: {
      readonly devices?: { readonly p2pPairing?: boolean; readonly relays?: ReadonlyArray<string> }
    }
  },
) {
  const p2pPairing = info.experimental?.devices?.p2pPairing
  if (p2pPairing === true) {
    const relay = customRelays(info.experimental?.devices?.relays)?.map(validRelayUrl).find(Boolean)
    if (relay) return `opencode-link join --relay ${shellQuote(relay)} -- ${shellQuote(code)}`
    return undefined
  }
  if (p2pPairing === false) {
    const server = info.urls.map(validRemoteServerUrl).find(Boolean)
    if (server) return `opencode-link join --server ${shellQuote(server)} -- ${shellQuote(code)}`
  }
  return undefined
}

const addWorker = Effect.fn("cli.link.add")(function* (name: string) {
  const client = yield* ensureDeviceClient()
  const invited = yield* Effect.tryPromise({
    try: (signal) => client.add({ name }, { signal }),
    catch: (cause) => cause,
  })
  // Print only the pairing code to stdout, suitable for pasting or scripting into `opencode-link join`.
  process.stdout.write(invited.code + EOL)
  const info = yield* Effect.tryPromise((signal) => client.info({ signal })).pipe(Effect.option)
  const hint = Option.isSome(info) ? formatWorkerJoinHint(invited.code, info.value) : undefined
  if (hint) process.stderr.write(hint + EOL)
})

export default Runtime.handler(
  Commands.commands.link,
  Effect.fn("cli.link")(function* (input: Runtime.Input<typeof Commands.commands.link>) {
    if (Option.isSome(input.name)) {
      if (input.remote) return yield* Effect.fail(new Error("--name cannot be combined with --remote"))
      if (Option.isSome(input.url)) return yield* Effect.fail(new Error("--name cannot be combined with --url"))
      const name = input.name.value
      return yield* addWorker(name).pipe(Effect.catch((error) => reportDeviceError(error, name)))
    }
    const standalone = Option.getOrElse(yield* Effect.serviceOption(Standalone), () => false)
    if (standalone)
      return yield* Effect.fail(
        new Error("--standalone starts a server for this command only; pairing needs one that keeps running."),
      )
    const serverFlag = yield* Effect.serviceOption(Server).pipe(Effect.map(Option.flatten))
    if (Option.isSome(serverFlag)) {
      if (input.remote) return yield* Effect.fail(new Error("--remote cannot be combined with --server"))
      const server = yield* ServerConnection.resolve()
      const client = OpenCode.make({ baseUrl: server.endpoint.url, headers: Service.headers(server.endpoint) })
      const info = yield* Effect.tryPromise({ try: () => client.server.info(), catch: (cause) => cause })
      const urls = Option.isSome(input.url) ? [input.url.value] : info.urls
      const pairing = yield* Effect.tryPromise({ try: () => client.server.pair(), catch: (cause) => cause })
      process.stdout.write(
        formatPairOutput({
          urls,
          code: pairing.code,
          expiresIn: pairing.expires_in,
          devices: info.experimental?.devices?.p2pPairing === true,
          relays: info.experimental?.devices?.relays,
        }),
      )
      return
    }
    const config = yield* ServiceConfig.read()
    if (config.disabled === true)
      return yield* Effect.fail(
        new Error("Pairing requires the background service; run `opencode service unset disabled` first"),
      )
    if (input.remote && Option.isSome(input.url))
      return yield* Effect.fail(new Error("--remote cannot be combined with --url"))
    if (input.remote && config.remote === undefined) {
      yield* ServiceConfig.assertRemoteAllowed()
      if (!(yield* remoteConsent(config, input))) return
      // Changing the setting restarts the service, and the ensure below starts it again with the tunnel.
      yield* ServiceConfig.set("remote", "true")
    }
    const endpoint = yield* Service.ensure(yield* ServiceConfig.options())
    const client = OpenCode.make({ baseUrl: endpoint.url, headers: Service.headers(endpoint) })
    // Before waiting for the tunnel URL, so a deny policy fails immediately instead of timing out.
    if (input.remote) yield* ServiceConfig.assertRemoteAllowed(client)
    const target = yield* pairingTarget(client, input)
    const pairing = yield* Effect.tryPromise({ try: () => client.server.pair(), catch: (cause) => cause })
    process.stdout.write(
      formatPairOutput({
        urls: target.urls,
        code: pairing.code,
        expiresIn: pairing.expires_in,
        devices: target.devices,
        relays: target.relays,
      }),
    )

    if (target.devices || input.remote || Option.isSome(input.url)) return
    const url = new URL(endpoint.url)
    if (!["localhost", "127.0.0.1", "[::1]"].includes(url.hostname)) return
    process.stderr.write(
      [
        `  Over SSH? Forward the port, then open the link on your machine:`,
        `  ssh -L ${url.port}:${url.hostname}:${url.port} <host>`,
        `  If port ${url.port} is busy locally, forward another port and use it in the link.`,
        "",
        "  To connect from other devices, run `opencode service set hostname 0.0.0.0`.",
        "",
      ].join(EOL) + EOL,
    )
  }),
)

export const remoteWarning = [
  "This will expose your OpenCode server to the internet.",
  "Traffic is end-to-end encrypted, and access is limited to paired devices and your server password.",
  "To pair without enabling remote access, run `opencode link` without the --remote flag.",
].join(EOL)

export interface RemoteConsentPrompt {
  readonly interactive: () => boolean
  readonly confirm: () => Promise<boolean | symbol>
}

const terminalPrompt: RemoteConsentPrompt = {
  interactive: () => Boolean(process.stdin.isTTY && process.stdout.isTTY),
  confirm: () => confirm({ message: "Expose your server to the internet?", initialValue: true }),
}

// Remote access is only explained and accepted the first time it is turned on; once accepted, pairing goes straight
// through. Returns whether remote access may be enabled.
export const remoteConsent = Effect.fn("cli.pair.remote-consent")(function* (
  config: ServiceConfig.Info,
  input: { readonly yes: boolean },
  terminal: RemoteConsentPrompt = terminalPrompt,
) {
  if (config.remote !== undefined || config.remoteAccepted === true) return true
  if (!input.yes && !terminal.interactive()) {
    process.stderr.write([remoteWarning, "Run interactively or pass --yes to continue."].join(EOL) + EOL)
    process.exitCode = 1
    return false
  }
  log.warn(remoteWarning)
  if (!input.yes) {
    const accepted = yield* Effect.promise(terminal.confirm)
    if (isCancel(accepted)) {
      cancel("Remote access was not enabled. Run `opencode link` to pair without it.")
      process.exitCode = 130
      return false
    }
    if (accepted !== true) {
      log.info("Remote access was not enabled. Run `opencode link` to pair without it.")
      return false
    }
  }
  yield* ServiceConfig.acceptRemote()
  return true
})

const pairingTarget = Effect.fnUntraced(function* (
  client: ReturnType<typeof OpenCode.make>,
  input: Runtime.Input<typeof Commands.commands.link>,
) {
  if (input.remote) return yield* remoteTarget(client)
  const info = yield* Effect.tryPromise(() => client.server.info())
  return {
    urls: Option.isSome(input.url) ? [input.url.value] : info.urls,
    devices: info.experimental?.devices?.p2pPairing === true,
    relays: info.experimental?.devices?.relays,
  }
})

// The service attaches the tunnel in the background, so wait for its URL to appear in server info.
const remoteTarget = Effect.fnUntraced(function* (client: ReturnType<typeof OpenCode.make>) {
  const tunnelURL = Effect.gen(function* () {
    const route = (yield* ServiceConfig.read()).remote?.route
    const hostname = route === undefined ? undefined : yield* RemoteTunnel.hostname(route)
    const info = yield* Effect.tryPromise(() => client.server.info())
    const url = info.urls.find((candidate) => hostname !== undefined && new URL(candidate).hostname === hostname)
    if (url === undefined) return yield* Effect.fail(new Error("Remote tunnel is not ready"))
    return {
      urls: [url],
      devices: info.experimental?.devices?.p2pPairing === true,
      relays: info.experimental?.devices?.relays,
    }
  })
  return yield* tunnelURL.pipe(
    Effect.retry({ schedule: Schedule.spaced("1 second") }),
    Effect.timeoutOrElse({
      duration: "3 minutes",
      orElse: () =>
        Effect.fail(
          new Error(
            [
              "Timed out waiting for the remote tunnel; run `opencode link --remote` again to retry.",
              // The service may not inherit the shell's environment, and Bun ignores the Windows system (WinINET) proxy.
              "Behind an HTTP proxy, give the background service its address with `opencode service set env HTTPS_PROXY <url>` (and `NO_PROXY` for hosts to reach directly).",
            ].join(EOL),
          ),
        ),
    }),
  )
})

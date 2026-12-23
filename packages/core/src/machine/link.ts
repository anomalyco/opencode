export * as Link from "./link.js"

import { Cause, Effect, Option, Result, Schema } from "effect"
import type { Scope } from "effect"
import { Environment } from "../environment/index.js"
import { Frames } from "./frames.js"
import { Identity } from "./identity.js"
import { Machine } from "./index.js"
import { Machines } from "./machines.js"
import { Mux } from "./mux.js"
import { Noise } from "./noise.js"
import { FromWorker, Hello, PROTOCOL_MAX, PROTOCOL_MIN, ToWorker, WORKER_VERSION } from "./wire.js"

// The handshake that opens a link between the home (the OpenCode server) and a machine that connects to it: a worker
// today, any client later. The side that opens the connection calls `dial`; the home calls `accept`. Both end holding
// the peer's proven identity and two ciphers for everything that follows, over a carrier that may pass through relays
// neither side trusts.
//
// It is Noise XX with the dialling side as initiator. Each side proves its long-term Ed25519 identity by signing a
// Noise static key made for this one connection together with the handshake hash so far. The home proves itself
// first, in message 2; the dialling side checks it against the home key it was given before it writes message 3, the
// one that carries its own identity and, on first contact, its join secret. Every field is fixed-size raw bytes, so the
// Rust worker reads and writes these without lengths or JSON:
//
//   1  worker -> home   e                                                                        32 bytes
//   2  home -> worker   e, s, { home key || sign(home key, HOME || home static || h1) }         192 bytes
//   3  worker -> home   s, { worker key || sign(worker key, MACHINE || worker static || h2)
//                              || has secret || secret }                                         193 bytes
//   then the home's first transport message, the machine's name in UTF-8, and frames.ts from there on
//
// h1 is the hash once message 1 is read and h2 once message 2 is read; both sides hold the same h at each step.
//
// Bytes are copied on the way in and on the way out, as in noise.ts.

const text = (value: string) => new TextEncoder().encode(value)
const PROTOCOL = PROTOCOL_MAX
// Matches Rust opencode-worker's `is_valid_machine_name`: `Machines.Name` (^[a-z][a-z0-9-]{1,62}$ and != "local").
const isWelcomeName = Schema.is(Machines.Name)
const isValidWelcomeName = (name: string): boolean => isWelcomeName(name)
const toWelcomeName = (machine: string) => {
  if (isValidWelcomeName(machine)) return machine
  const slug = machine.toLowerCase().replace(/[^a-z0-9-]/g, "-")
  const candidate = (/^[a-z]/.test(slug) ? slug : `w-${slug}`).slice(0, 63)
  return isValidWelcomeName(candidate) ? candidate : "workspace"
}
const PROLOGUE = text("opencode-link-v1")
const HOME = text("opencode-link-v1/home:")
const MACHINE = text("opencode-link-v1/machine:")
const KEY = 32
const SIGNATURE = 64
const TAG = 16
// A reconnect sends zeros where an enrolment sends its secret, so a relay cannot tell the two apart by length.
const NO_SECRET = new Uint8Array(KEY)
const FIRST = KEY
const SECOND = KEY + KEY + TAG + (KEY + SIGNATURE) + TAG
const THIRD = KEY + TAG + (KEY + SIGNATURE + 1 + KEY) + TAG
const DEADLINE = "10 seconds"
/** Each direction rekeys after this many transport messages: 2^20 frames of at most 64 KiB is 64 GiB per AES-GCM key. */
const REKEY_INTERVAL = 2 ** 20
/** Large file writes yield the outbound lane to control, interactive, and metadata traffic. */
const BULK_WRITE_THRESHOLD = 16 * 1024

const prioritizeToWorker = (message: ToWorker) =>
  message.type !== "fs" ||
  (message.call !== "write" && message.call !== "append") ||
  message.bytes.byteLength <= BULK_WRITE_THRESHOLD

/** A CipherState as JSON: its key in base64url and its nonce in decimal, so a nonce past 2^53 keeps every digit. */
const CipherStateSnapshot = Schema.Struct({ key: Schema.Uint8ArrayFromBase64Url, nonce: Schema.BigIntFromString })

/**
 * What `resume` needs to carry on a link `serve` was serving, with no handshake and no hello: the machine the handshake
 * proved, the hello the driver is given, and both ciphers as they stand. Its JSON form fits a Durable Object WebSocket
 * attachment. The transport inside is a live key and nonce: whoever holds it must keep a single copy in use, see
 * `Noise.Transport.snapshot`.
 */
export const Resumable = Schema.Struct({
  machine: Environment.ID,
  hello: Hello,
  /**
   * The worker key the handshake proved, base64url. Absent in a state saved before it was carried, whose link is still
   * the one that key proved when it was opened.
   */
  key: Schema.optionalKey(Schema.String),
  transport: Schema.Struct({ send: CipherStateSnapshot, receive: CipherStateSnapshot }),
  /** Present on protocol 4 (`mux-v1`) links so a hibernating socket restores channel 1 credits and IDs. */
  mux: Schema.optionalKey(Mux.ResumableState),
})
export type Resumable = typeof Resumable.Type

export interface ServeOptions {
  /**
   * Called with the link's state once its hello is read, then after every transport message it encrypts or decrypts,
   * in the same synchronous step as the cipher's change, so a caller that saves it never holds a nonce already used.
   * `undefined` while a message is half across in either direction: resuming then would splice its pieces. Nothing is
   * called during the handshake: a link cut before its hello cannot be resumed.
   */
  readonly persist?: (state: Resumable | undefined) => void
  /**
   * Called once `hello-refused` has been handed to the carrier, so an endpoint that drops refused handshakes at once
   * can close gracefully when an authenticated worker's hello was rejected and let the hint reach it.
   */
  readonly helloRefused?: () => void
  /** Receiver credit budgets for protocol 4 (`mux-v1`) links (for example `Mux.WORKERD_BUDGETS` on Durable Objects). */
  readonly budgets?: Mux.Budgets
}

/** The carrier ended: the connection under it closed. */
export class Closed extends Schema.TaggedError<Closed>()("Link.Closed", {}) {}

/**
 * One failure for every refused handshake, on either side, saying nothing about which step refused it. The caller
 * closes the carrier; nothing more is sent on it.
 */
export class Refused extends Schema.TaggedError<Refused>()("Link.Refused", {}) {
  override get message() {
    return "The link was refused."
  }
}

/**
 * Carries one binary message at a time, in order: a WebSocket, through whatever relays it. Both `send` and `receive`
 * must be interruptible, or `accept`'s deadline cannot cut short a peer that stops reading or writing.
 */
export interface Carrier {
  /** Read on demand, so a path change is reflected by the next machine list. */
  readonly describe?: Machine.Connection["describe"]
  readonly send: (message: Uint8Array) => Effect.Effect<void>
  /** The next message, failing once the carrier has ended. */
  readonly receive: Effect.Effect<Uint8Array, Closed>
}

/**
 * Only for tests: the pinned transcript fixes the key pairs, and the rekey tests shorten the interval. Production
 * callers never set these and get fresh key pairs for every connection and a rekey every 2^20 messages.
 */
export interface Fixed {
  readonly static?: Noise.KeyPair
  readonly ephemeral?: Noise.KeyPair
  readonly rekeyInterval?: number
}

export interface DialOptions extends Fixed {
  /** The home's Ed25519 public key: the join string's on first contact, the caller's own record of it afterwards. */
  readonly home: Uint8Array
  /** The dialling side's long-term Ed25519 key, the one the home pairs with a machine. */
  readonly identity: Identity.Key
  /**
   * The join secret, on first contact only. Forget it only once `dial` succeeds: until then the caller cannot know
   * whether the home received it, and a home that already paired this key lets it in again whatever secret it brings.
   */
  readonly secret?: Uint8Array
}

type Authenticate = (peer: {
  readonly key: Uint8Array
  readonly hasSecret: boolean
  readonly secret: Uint8Array
}) => Effect.Effect<Environment.ID, Refused>

// A key the home already knows is a reconnect whatever else the message carries; an unknown key needs a valid secret.
const authenticateMachine =
  (machines: Machines.Interface): Authenticate =>
  (peer) =>
    machines.identify(peer.key).pipe(
      Effect.catch(() => {
        if (peer.hasSecret)
          return machines.join({ secret: peer.secret, key: peer.key }).pipe(Effect.mapError(() => new Refused()))
        return Effect.fail(new Refused())
      }),
    )

/**
 * Logs why this side refused a handshake, then fails with the bare `Refused`: the peer still learns nothing. Defects
 * (such as an unexpected crypto crash) warn; ordinary refusals (bad key, timeout, closed peer) stay at debug so an
 * unauthenticated peer cannot spam warnings.
 */
const refuse = (step: string) => (cause: Cause.Cause<unknown>) =>
  (Cause.hasInterruptsOnly(cause)
    ? Effect.void
    : Cause.hasDies(cause)
      ? Effect.logWarning(`${step} refused the link`, cause)
      : Effect.logDebug(`${step} refused the link`, cause)
  ).pipe(Effect.andThen(Effect.fail(new Refused())))

/**
 * The home's side, called with the carrier of a connection it received.
 *
 * Proves the home's key to the peer, then requires the peer's proof of its own key. A key the home has paired is a
 * reconnect; a key it has not is paired only with a valid join secret for one of its machines. On success the home
 * has already sent the welcome, the machine's name, and returns that machine's id with `send` and `receive`, the
 * ciphers for every later message on this carrier, in order.
 *
 * Anything else, including ten seconds passing, is `Refused`, and nothing that says why reaches the peer: the caller
 * closes the carrier. Interrupting `accept` interrupts it; that is never turned into `Refused`.
 */
export const accept = Effect.fn("Link.accept")(
  function* (carrier: Carrier, fixed: Fixed = {}) {
    const machines = yield* Machines.Service
    const identity = yield* Identity.Service
    const accepted = yield* handshake(carrier, authenticateMachine(machines), fixed, identity)
    return { machine: accepted.machine, send: accepted.ciphers.send, receive: accepted.ciphers.receive }
  },
  Effect.timeout(DEADLINE),
  Effect.catchCause(refuse("Link.accept")),
)

export type ParsedHello =
  | { readonly _tag: "Accepted"; readonly hello: Hello }
  | { readonly _tag: "Rejected"; readonly reason: Machine.Refusal }

/** A worker's first message: its hello, or why the home cannot serve it. */
export const parseHello = (bytes: Uint8Array): ParsedHello => {
  const unreadable: ParsedHello = { _tag: "Rejected", reason: { type: "protocol-error" } }
  const message = Option.flatMap(decodeUtf8(bytes), decodeJson)
  const version = Option.flatMap(message, decodeHelloProtocol)
  if (Option.isNone(message) || Option.isNone(version)) return unreadable
  if (version.value.protocol < PROTOCOL_MIN || version.value.protocol > PROTOCOL_MAX)
    return { _tag: "Rejected", reason: { type: "protocol-mismatch", worker: version.value.protocol, server: PROTOCOL } }
  const hello = decodeHello(message.value)
  if (Option.isNone(hello)) return unreadable
  return { _tag: "Accepted", hello: hello.value }
}

/** Logs why a worker that proved its key was refused its hello. */
export const logRefusal = (machine: Environment.ID, reason: Machine.Refusal) =>
  Effect.logWarning(`Refused machine ${machine}: ${Machine.describeRefusal(reason)}`)

const serveWith = Effect.fnUntraced(function* (
  carrier: Carrier,
  authenticate: Authenticate,
  refused: (machine: Environment.ID, reason: Machine.Refusal) => Effect.Effect<void>,
  fixed: Fixed,
  options: ServeOptions,
  identity: Identity.Signer,
) {
  const accepted = yield* Effect.gen(function* () {
    const accepted = yield* handshake(carrier, authenticate, fixed, identity)
    return { ...accepted, first: yield* Frames.read(carrier, accepted.ciphers.receive) }
  }).pipe(Effect.timeout(DEADLINE), Effect.catchCause(refuse("Link.serve")))
  const parsed = parseHello(accepted.first)
  if (parsed._tag === "Rejected") {
    yield* logRefusal(accepted.machine, parsed.reason)
    yield* refused(accepted.machine, parsed.reason)
    // Tells a worker on another protocol which protocols this home speaks and, when it is the older one, a version it
    // would serve, so it can update itself. Best effort: the refusal stands whether or not this reaches it.
    if (parsed.reason.type === "protocol-mismatch") {
      const sent = yield* toWorker
        .encode({
          type: "hello-refused",
          reason: "protocol-mismatch",
          minProtocol: PROTOCOL_MIN,
          maxProtocol: PROTOCOL_MAX,
          ...(parsed.reason.worker < PROTOCOL_MIN ? { recommendedVersion: WORKER_VERSION } : {}),
        })
        .pipe(
          Effect.flatMap((bytes) => Frames.write(carrier, accepted.ciphers.send, bytes)),
          Effect.as(true),
          Effect.timeout(DEADLINE),
          Effect.orElseSucceed(() => false),
        )
      if (sent) options.helloRefused?.()
    }
    return yield* new Refused()
  }
  return yield* open(carrier, { ...accepted, hello: parsed.hello }, options)
})

/** A link past its hello: its frames or mux session, and `options.persist` told of every cipher change from now on. */
const open = Effect.fnUntraced(function* (
  carrier: Carrier,
  link: {
    readonly machine: Environment.ID
    readonly hello: Hello
    readonly key?: string
    readonly transport: Noise.Transport
    readonly ciphers: Frames.Ciphers
    readonly mux?: Mux.ResumableState
    readonly sendSettings?: boolean
  },
  options: ServeOptions,
) {
  const persist = options.persist
  const isMux = link.hello.protocol === 4
  const state = { sending: false, receiving: false, cleared: false }
  let muxRef: Mux.Session<Exclude<FromWorker, Hello>, ToWorker> | undefined
  const clear = () => {
    if (!persist || state.cleared) return
    state.cleared = true
    persist(undefined)
  }
  const save = () => {
    if (!persist) return
    if (state.sending || state.receiving) return clear()
    const muxSnapshot = isMux ? muxRef?.snapshot() : undefined
    if (isMux && !muxSnapshot) return clear()
    // A failed cipher ends the link: nothing is resumable.
    const transport = link.transport.snapshot()
    if (Result.isFailure(transport)) return clear()
    state.cleared = false
    persist({
      machine: link.machine,
      hello: link.hello,
      ...(link.key === undefined ? {} : { key: link.key }),
      transport: transport.success,
      ...(muxSnapshot === undefined ? {} : { mux: muxSnapshot }),
    })
  }
  const continues = isMux ? Mux.continues : Frames.continues
  const ciphers: Frames.Ciphers = persist
    ? {
        send: {
          encrypt: (plaintext) => {
            const result = link.ciphers.send.encrypt(plaintext)
            state.sending = Result.isSuccess(result) && continues(plaintext)
            if (!isMux) {
              save()
              return result
            }
            clear()
            return result
          },
        },
        receive: {
          decrypt: (ciphertext) => {
            const result = link.ciphers.receive.decrypt(ciphertext)
            state.receiving = Result.isSuccess(result) && continues(result.success)
            // On mux links, clear immediately on decrypt so a mid-turn state never persists an un-applied frame;
            // Mux.open calls onStateChange() right after handleFrame updates credits.
            if (!isMux) {
              save()
              return result
            }
            clear()
            return result
          },
        },
      }
    : link.ciphers
  if (!isMux) {
    save()
    const frames = yield* Frames.open(carrier, ciphers, workerCodec, { prioritize: prioritizeToWorker })
    const connection: Machine.Connection = {
      hello: link.hello,
      ...(link.key === undefined ? {} : { key: link.key }),
      send: frames.send,
      messages: frames.messages,
      describe: carrier.describe,
    }
    return { machine: link.machine, connection }
  }
  const desc = carrier.describe?.()
  const isRelayed = desc?.type === "iroh" && desc.route?.path === "relayed"
  const mux = yield* Mux.open(carrier, ciphers, workerCodec, {
    role: "home",
    budgets: options.budgets,
    relayed: isRelayed,
    sendSettings: link.sendSettings ?? true,
    initialState: link.mux,
    onStateChange: save,
  })
  muxRef = mux
  save()
  const connection: Machine.Connection = {
    hello: link.hello,
    ...(link.key === undefined ? {} : { key: link.key }),
    send: mux.send,
    messages: mux.messages,
    describe: carrier.describe,
    mux,
  }
  return { machine: link.machine, connection }
})

/**
 * The home's side of a connection to a worker, called with the carrier it received.
 *
 * Runs `accept`'s handshake, then requires the worker's first message to be a valid hello, all inside the same ten
 * seconds. Returns the machine the handshake proved, which the hello cannot change, and a `Connection` for the driver:
 * the caller serves it with `Machines.connect(machine, connection)` in the scope the link's fibers live in, and closes
 * that scope and the carrier once it returns. Anything else before that is `Refused`, as with `accept`, except that a
 * paired worker whose hello fails with a protocol mismatch is sent a best-effort `hello-refused` hint first.
 */
export const serve = Effect.fn("Link.serve")(function* (
  carrier: Carrier,
  fixed: Fixed = {},
  options: ServeOptions = {},
) {
  const machines = yield* Machines.Service
  const identity = yield* Identity.Service
  return yield* serveWith(carrier, authenticateMachine(machines), machines.refuse, fixed, options, identity)
})

/**
 * Carries on a link `serve` was serving, from the state `options.persist` last saved, over the same carrier: no
 * handshake and no hello, so the worker sees nothing happen. Returns what `serve` does, for `Machines.connect`.
 * `Refused` when the state holds no usable cipher. The caller must have stopped the copy it resumes from, and
 * `fixed.rekeyInterval` must be the one the link was served with.
 */
export const resume = Effect.fn("Link.resume")(function* (
  carrier: Carrier,
  state: Resumable,
  fixed: Fixed = {},
  options: ServeOptions = {},
) {
  const transport = yield* Effect.fromResult(Noise.restoreTransport(state.transport)).pipe(
    Effect.mapError(() => new Refused()),
  )
  const interval = fixed.rekeyInterval ?? REKEY_INTERVAL
  // Only the count since the last rekey matters, and it stays exact however large the nonce.
  const ciphers = Frames.rekeying(transport, interval, {
    sent: Number(state.transport.send.nonce % BigInt(interval)),
    received: Number(state.transport.receive.nonce % BigInt(interval)),
  })
  if (state.hello.protocol === 4 && !state.mux) return yield* new Refused()
  return yield* open(
    carrier,
    {
      machine: state.machine,
      hello: state.hello,
      ...(state.key === undefined ? {} : { key: state.key }),
      transport,
      ciphers,
      ...(state.mux === undefined ? {} : { mux: state.mux }),
      sendSettings: false,
    },
    options,
  )
})

export interface ServeDirectOptions {
  readonly machine: Environment.ID
  readonly peerKey: Uint8Array
  /** Explicit host-identity signer; when omitted, reads `Identity.Service` from context. */
  readonly hostIdentity?: Identity.Signer
}

const serveDirectWithIdentity = Effect.fn("Link.serveDirect")(function* (
  carrier: Carrier,
  options: { readonly machine: Environment.ID; readonly peerKey: Uint8Array },
  fixed: Fixed,
  identity: Identity.Signer,
) {
  const expected = new Uint8Array(options.peerKey)
  if (expected.length !== KEY) return yield* new Refused()
  return yield* serveWith(
    carrier,
    (peer) =>
      !peer.hasSecret && same(peer.key, expected) ? Effect.succeed(options.machine) : Effect.fail(new Refused()),
    () => Effect.void,
    fixed,
    {},
    identity,
  )
})

type DirectServed = Effect.Success<ReturnType<typeof serveDirectWithIdentity>>

/**
 * Serves a direct (pull-mode or relay-bridged) link to a worker whose Ed25519 public key `peerKey` is already
 * pinned by the caller (e.g. a cloud VM or sandbox binding), without consulting `Machines.Service`.
 */
export function serveDirect(
  carrier: Carrier,
  options: ServeDirectOptions & { readonly hostIdentity: Identity.Signer },
  fixed?: Fixed,
): Effect.Effect<DirectServed, Refused, Scope.Scope>
export function serveDirect(
  carrier: Carrier,
  options: ServeDirectOptions,
  fixed?: Fixed,
): Effect.Effect<DirectServed, Refused, Scope.Scope | Identity.Service>
export function serveDirect(
  carrier: Carrier,
  options: ServeDirectOptions,
  fixed: Fixed = {},
): Effect.Effect<DirectServed, Refused, Scope.Scope | Identity.Service> {
  if (options.hostIdentity) return serveDirectWithIdentity(carrier, options, fixed, options.hostIdentity)
  return Effect.flatMap(Identity.Service, (identity) => serveDirectWithIdentity(carrier, options, fixed, identity))
}

const handshake = Effect.fnUntraced(function* (
  carrier: Carrier,
  authenticate: Authenticate,
  fixed: Fixed,
  identity: Identity.Signer,
) {
  const local = fixed.static ?? Noise.generateKeyPair()
  const noise = yield* Effect.fromResult(
    Noise.handshake({ initiator: false, prologue: PROLOGUE, static: local, ephemeral: fixed.ephemeral }),
  )
  yield* Effect.fromResult(noise.read(yield* receive(carrier, FIRST)))
  const signature = yield* identity.sign(concat(HOME, local.publicKey, yield* Effect.fromNullishOr(noise.hash)))
  yield* carrier.send(yield* Effect.fromResult(noise.write(concat(yield* identity.publicKey(), signature))))
  const h2 = yield* Effect.fromNullishOr(noise.hash)
  const payload = yield* Effect.fromResult(noise.read(yield* receive(carrier, THIRD)))
  const key = payload.slice(0, KEY)
  const signed = concat(MACHINE, yield* Effect.fromNullishOr(noise.remoteStatic), h2)
  if (!Identity.verify(key, signed, payload.subarray(KEY, KEY + SIGNATURE))) return yield* new Refused()
  const flag = payload[KEY + SIGNATURE]
  const secret = payload.slice(KEY + SIGNATURE + 1)
  if (flag > 1 || (flag === 0 && !same(secret, NO_SECRET))) return yield* new Refused()
  const machine = yield* authenticate({ key, hasSecret: flag === 1, secret })
  const transport = yield* Effect.fromResult(noise.split())
  const ciphers = Frames.rekeying(transport, fixed.rekeyInterval ?? REKEY_INTERVAL)
  yield* carrier.send(yield* Effect.fromResult(ciphers.send.encrypt(text(toWelcomeName(machine)))))
  return { machine, key: Buffer.from(key).toString("base64url"), transport, ciphers }
})

/**
 * The side that opens the connection, called with the carrier it opened.
 *
 * Requires the home to prove the key in `options.home` first, and only then proves its own key and sends the join
 * secret, so the secret never reaches any other home. On success returns the machine name the home welcomed it as,
 * with `send` and `receive`, the ciphers for every later message on this carrier, in order.
 *
 * Anything else is `Refused`, and the caller closes the carrier. `dial` has no deadline of its own: the caller bounds
 * it, for example with `Effect.timeout`. Interrupting it interrupts it; that is never turned into `Refused`.
 */
export const dial = Effect.fn("Link.dial")(
  function* (carrier: Carrier, options: DialOptions) {
    const home = new Uint8Array(options.home)
    const secret = options.secret === undefined ? NO_SECRET : new Uint8Array(options.secret)
    if (secret.length !== KEY) return yield* new Refused()
    const local = options.static ?? Noise.generateKeyPair()
    const noise = yield* Effect.fromResult(
      Noise.handshake({ initiator: true, prologue: PROLOGUE, static: local, ephemeral: options.ephemeral }),
    )
    yield* carrier.send(yield* Effect.fromResult(noise.write(new Uint8Array(0))))
    const h1 = yield* Effect.fromNullishOr(noise.hash)
    const payload = yield* Effect.fromResult(noise.read(yield* receive(carrier, SECOND)))
    const signed = concat(HOME, yield* Effect.fromNullishOr(noise.remoteStatic), h1)
    if (!same(payload.subarray(0, KEY), home) || !Identity.verify(home, signed, payload.subarray(KEY)))
      return yield* new Refused()
    const signature = options.identity.sign(concat(MACHINE, local.publicKey, yield* Effect.fromNullishOr(noise.hash)))
    const flag = Uint8Array.of(options.secret === undefined ? 0 : 1)
    yield* carrier.send(
      yield* Effect.fromResult(noise.write(concat(options.identity.publicKey, signature, flag, secret))),
    )
    const ciphers = Frames.rekeying(yield* Effect.fromResult(noise.split()), options.rekeyInterval ?? REKEY_INTERVAL)
    const welcome = utf8.decode(yield* Effect.fromResult(ciphers.receive.decrypt(yield* carrier.receive)))
    if (!isValidWelcomeName(welcome)) return yield* new Refused()
    return { machine: welcome, send: ciphers.send, receive: ciphers.receive }
  },
  Effect.catchCause(refuse("Link.dial")),
)

/**
 * The side that opens the connection, called with the carrier it opened: the worker, and the reference for the Rust
 * one.
 *
 * Runs `dial`'s handshake and returns the machine name the home welcomed it as, `send` for messages to the home, and
 * `messages` from it, each a wire.ts message. A worker's first `send` must be its hello, or the home refuses it. The
 * link's fibers live in the caller's scope, and the link ends as `Frames.open` says, ending `messages`: the caller then
 * closes the carrier and that scope. Bounded and refused as `dial` is.
 */
export const connect = Effect.fn("Link.connect")(function* (carrier: Carrier, options: DialOptions) {
  const dialed = yield* dial(carrier, options)
  const frames = yield* Frames.open(carrier, dialed, { decode: toWorker.decode, encode: fromWorker.encode })
  return { machine: dialed.machine, send: frames.send, messages: frames.messages }
})

export interface ConnectMuxOptions extends DialOptions {
  readonly hello: Hello & { readonly protocol: 4 }
  readonly budgets?: Mux.Budgets
  readonly supportedChannels?: Mux.OpenOptions["supportedChannels"]
  readonly onOpen?: Mux.OpenOptions["onOpen"]
}

/**
 * Worker-side protocol 4 (`mux-v1`) connection helper (and TypeScript reference for the Rust worker).
 * Sends `Hello { protocol: 4 }` in wire-v3 framing, waits for the home's initial `SETTINGS` frame (or returns
 * `Refused` if the home replied with wire-v3 `hello-refused`), then opens a `Mux` session as `role: "worker"`.
 */
export const connectMux = Effect.fn("Link.connectMux")(function* (carrier: Carrier, options: ConnectMuxOptions) {
  const dialed = yield* dial(carrier, options)
  const encodedHello = yield* fromWorker.encode(options.hello).pipe(Effect.mapError(() => new Refused()))
  yield* Frames.write(carrier, dialed.send, encodedHello).pipe(Effect.mapError(() => new Refused()))
  // First post-Welcome frame from home must be mux-v1 SETTINGS (0x10). A wire-v3 frame (0x00/0x01) means hello-refused.
  const firstPlaintext = yield* carrier.receive.pipe(
    Effect.flatMap((ciphertext) => Effect.fromResult(dialed.receive.decrypt(ciphertext))),
    Effect.mapError(() => new Refused()),
  )
  if (!Mux.isMuxFrame(firstPlaintext)) return yield* new Refused()
  const firstFrame = yield* Effect.fromResult(Mux.decodeFrame(firstPlaintext)).pipe(
    Effect.mapError(() => new Refused()),
  )
  if (firstFrame._tag !== "Settings") return yield* new Refused()
  const mux = yield* Mux.open(carrier, dialed, { decode: toWorker.decode, encode: fromWorker.encode }, {
    role: "worker",
    budgets: options.budgets,
    sendSettings: true,
    supportedChannels: options.supportedChannels,
    onOpen: options.onOpen,
    initialState: {
      cs: firstFrame.settings.controlCredit,
      cr: (options.budgets ?? Mux.DEFAULT_BUDGETS).control,
      cc: 0,
      cw: (options.budgets ?? Mux.DEFAULT_BUDGETS).control,
      nc: 2,
      lr: 0,
      mb: firstFrame.settings.maxBulkPayload ?? Mux.MAX_PAYLOAD,
      ps: true,
    },
  })
  return { machine: dialed.machine, mux, send: mux.send, messages: mux.messages }
})

/** The next message, refused unless it has exactly the length its step's layout gives it, before Noise reads it. */
const receive = (carrier: Carrier, length: number) =>
  Effect.flatMap(carrier.receive, (message) =>
    message.length === length ? Effect.succeed(message) : Effect.fail(new Refused()),
  )

const utf8 = new TextDecoder("utf-8", { fatal: true })

/** A wire.ts message as the UTF-8 JSON a frame carries. */
const json = <T>(schema: Schema.Codec<T, string>): Frames.Codec<T, T> => ({
  decode: (bytes) =>
    Effect.flatMap(
      Effect.try(() => utf8.decode(bytes)),
      Schema.decodeEffect(schema),
    ),
  encode: (message) => Effect.map(Schema.encodeEffect(schema)(message), text),
})
const decodeHelloProtocol = Schema.decodeUnknownOption(
  Schema.Struct({ type: Schema.Literal("hello"), protocol: Schema.Number }),
)
const decodeHello = Schema.decodeUnknownOption(Hello)
const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))
const decodeUtf8 = Option.liftThrowable((bytes: Uint8Array) => utf8.decode(bytes))
const fromWorker = json(Schema.fromJsonString(FromWorker))
const toWorker = json(Schema.fromJsonString(ToWorker))

export const workerCodec: Frames.Codec<Exclude<FromWorker, Hello>, ToWorker> = {
  // A second hello is as bad as any other message that is not valid here.
  decode: (bytes) =>
    Effect.flatMap(fromWorker.decode(bytes), (message) =>
      message.type === "hello" ? Effect.fail(new Refused()) : Effect.succeed(message),
    ),
  encode: toWorker.encode,
}

const concat = (...parts: ReadonlyArray<Uint8Array>) => new Uint8Array(Buffer.concat(parts))

const same = (left: Uint8Array, right: Uint8Array) => Buffer.compare(left, right) === 0

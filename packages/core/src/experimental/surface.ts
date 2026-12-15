export * as Surface from "./surface.js"
import { randomBytes } from "node:crypto"
import { Option, Schema } from "effect"

const coordinate = Schema.Number.check(Schema.isBetween({ minimum: 0, maximum: 1 }))
const delta = Schema.Number.check(Schema.isBetween({ minimum: -2048, maximum: 2048 }))
const dimension = Schema.Int.check(Schema.isBetween({ minimum: 240, maximum: 1600 }))
const point = { x: coordinate, y: coordinate }
const Input = Schema.Union([
  Schema.Struct({
    kind: Schema.Literal("pointer"),
    action: Schema.Literals(["move", "click", "down", "up"]),
    ...point,
  }),
  Schema.Struct({ kind: Schema.Literal("wheel"), ...point, dx: delta, dy: delta }),
  Schema.Struct({
    kind: Schema.Literal("keyboard"),
    key: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(32)),
  }),
  Schema.Struct({ kind: Schema.Literal("resize"), width: dimension, height: dimension }),
])
export type Input = typeof Input.Type
export type Capabilities = Record<Input["kind"] | "clipboard" | "touch" | "ime", boolean> & {
  control_isolation: "surface" | "window" | "display"
}
export interface Provider {
  readonly capabilities: Capabilities
  frame(): Promise<Uint8Array>
  input(event: Input, active: () => boolean): Promise<void>
  blackout(paused: boolean): void | Promise<void>
  reset?(): Promise<void>
  // Erase private state without resuming observation after losing a controller.
  discard?(): Promise<void>
}

const serial = Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 0xffffffff }))
const lease = Schema.String
const command = Schema.Union([
  Schema.Struct({ type: Schema.Literal("take") }),
  Schema.Struct({ type: Schema.Literal("presented"), frame: serial }),
  Schema.Struct({ type: Schema.Literals(["renew", "release"]), lease }),
  Schema.Struct({ type: Schema.Literal("input"), lease, seq: serial, generation: serial, event: Input }),
])
const parse = Schema.decodeUnknownOption(Schema.fromJsonString(command))
const token = () => randomBytes(32).toString("base64url")
type Offer = { provider: Provider; label: string; busy: boolean }
type Ticket = { offer: Offer; capabilities: Capabilities; audience: string; expires: number }
export class Registry {
  private offers = new Map<string, Offer>()
  private tickets = new Map<string, Ticket>()
  constructor(private now = () => performance.now()) {}

  register(id: string, label: string, provider: Provider) {
    if (this.offers.has(id) || Array.from(this.offers.values()).some((x) => x.provider === provider))
      throw Error("Duplicate surface")
    this.offers.set(id, { label, provider, busy: false })
  }

  list() {
    return Array.from(this.offers, ([id, offer]) => ({ id, label: offer.label }))
  }

  ticket(id: string, audience: string, inputs: string[]) {
    const offer = this.offers.get(id)
    for (const [key, t] of this.tickets) if (t.expires <= this.now()) this.tickets.delete(key)
    if (!offer || offer.busy || this.tickets.size >= 64) return
    const capabilities = { ...offer.provider.capabilities }
    for (const name of ["pointer", "keyboard", "wheel", "resize", "clipboard", "touch", "ime"] as const)
      capabilities[name] &&= inputs.includes(name)
    const key = "t-" + token()
    this.tickets.set(key, { offer, capabilities, audience, expires: this.now() + 30000 })
    return key
  }

  consume(key: string, audience: string, send: (data: string | Uint8Array) => void) {
    const ticket = this.tickets.get(key)
    this.tickets.delete(key)
    if (!ticket || ticket.expires <= this.now() || ticket.audience !== audience || ticket.offer.busy) return
    const { offer, capabilities } = ticket
    for (const [k, t] of this.tickets) if (t.offer === offer) this.tickets.delete(k)
    offer.busy = true
    const provider = offer.provider
    const now = this.now
    let closed = false
    let owner: string | undefined
    let privateState = false
    let expires = 0
    let generation = 1
    let frame = 0
    let pending = 0
    let presented = 0
    let sentGeneration = 0
    let previous: Buffer | undefined
    let seq = 0
    let queue = Promise.resolve()
    let depth = 0
    let capture: Promise<void> | undefined
    let awaitingSince = 0
    const reply = (data: object) => send(JSON.stringify(data))
    const live = () => !closed && (!owner || now() < expires) && (!pending || now() - awaitingSince < 10000)
    const stop = () => {
      if (closed) return
      closed = true
      owner = undefined
      // A lost controller must not hand back implicitly. Never re-admit until in-flight work and cleanup finish.
      void Promise.allSettled([queue, capture])
        .then(() => provider.reset?.())
        .then(() => (privateState ? provider.discard?.() : undefined))
        .then(
          () => {
            if (privateState && !provider.discard) return
            offer.busy = false
          },
          () => {},
        )
    }
    const check = () => {
      if (!live()) throw Error("Expired surface")
    }
    return {
      ready: () => reply({ type: "ready", capabilities }),
      live,
      stop,
      capture() {
        if (!live() || capture || pending || depth) return
        const revision = generation
        capture = provider
          .frame()
          .then((bytes) => {
            if (!live() || revision !== generation || previous?.equals(bytes)) return
            if (!bytes.length || bytes.length > 4 * 1024 * 1024 || frame === 0xffffffff) throw Error("Invalid frame")
            const data = Buffer.allocUnsafe(8 + bytes.length)
            sentGeneration = revision
            pending = ++frame
            awaitingSince = now()
            data.writeUInt32BE(frame)
            data.writeUInt32BE(generation, 4)
            data.set(bytes, 8)
            previous = data.subarray(8)
            send(data)
          })
          .finally(() => {
            capture = undefined
          })
        return capture
      },
      receive(raw: string) {
        const decoded = parse(raw)
        if (Option.isNone(decoded) || ++depth > 64 || !live()) {
          stop()
          return Promise.reject(Error("Invalid request"))
        }
        const msg = decoded.value
        if (msg.type === "renew" && owner && owner === msg.lease) {
          depth--
          expires = now() + 10000
          return Promise.resolve()
        }
        queue = queue
          .then(async () => {
            check()
            if (msg.type === "presented") {
              if (pending !== msg.frame) throw Error("Unknown frame")
              pending = 0
              presented = sentGeneration
              return
            }
            if (msg.type === "take") {
              if (owner || presented !== generation || !Object.values(capabilities).includes(true))
                throw Error("Control unavailable")
              privateState = true
              await provider.blackout(true)
              check()
              owner = token()
              expires = now() + 10000
              reply({ type: "granted", lease: owner })
              return
            }
            if (!owner || owner !== msg.lease) throw Error("Invalid lease")
            if (msg.type === "renew") throw Error("Invalid renewal")
            if (msg.type === "release") {
              await provider.reset?.()
              check()
              owner = undefined
              await provider.blackout(false)
              privateState = false
              check()
              reply({ type: "watch" })
              return
            }
            if (
              msg.type !== "input" ||
              msg.seq <= seq ||
              msg.generation !== generation ||
              presented !== generation ||
              !capabilities[msg.event.kind]
            )
              throw Error("Invalid input")
            seq = msg.seq
            if (msg.event.kind === "resize") {
              await capture
              check()
            }
            const current = owner
            await provider.input(msg.event, () => owner === current && live())
            check()
            if (msg.event.kind === "resize") {
              generation++
              previous = undefined
            }
            reply({ type: "applied", seq })
          })
          .finally(() => {
            depth--
          })
        return queue.catch((error) => {
          stop()
          throw error
        })
      },
    }
  }
}

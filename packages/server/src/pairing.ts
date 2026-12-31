export * as ServerPairing from "./pairing"

import { Cache, Clock, Context, Duration, Effect, Layer } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { createHash, randomBytes } from "node:crypto"

export const TTL = Duration.minutes(5)
export const MAX_ACTIVE_CODES = 8
export const MAX_MISSES = 10
export const JUST_REDEEMED_TTL = Duration.seconds(60)
export const TERMINAL_STATUS_TTL = Duration.minutes(5)

const TTL_MS = Duration.toMillis(TTL)
const TTL_SECONDS = Duration.toSeconds(TTL)
const JUST_REDEEMED_TTL_MS = Duration.toMillis(JUST_REDEEMED_TTL)
const TERMINAL_STATUS_TTL_MS = Duration.toMillis(TERMINAL_STATUS_TTL)
const CODE_HASH_DOMAIN = "opencode-pair.v1.code-hash"

/** Canonical LF-terminated BIP-39 English wordlist SHA-256 hex digest. */
export const BIP39_WORDLIST_SHA256 = "2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda"

const BIP39_WORDS_RAW = `
abandon ability able about above absent absorb abstract absurd abuse access accident account accuse achieve acid
acoustic acquire across act action actor actress actual adapt add addict address adjust admit adult advance
advice aerobic affair afford afraid again age agent agree ahead aim air airport aisle alarm album
alcohol alert alien all alley allow almost alone alpha already also alter always amateur amazing among
amount amused analyst anchor ancient anger angle angry animal ankle announce annual another answer antenna antique
anxiety any apart apology appear apple approve april arch arctic area arena argue arm armed armor
army around arrange arrest arrive arrow art artefact artist artwork ask aspect assault asset assist assume
asthma athlete atom attack attend attitude attract auction audit august aunt author auto autumn average avocado
avoid awake aware away awesome awful awkward axis baby bachelor bacon badge bag balance balcony ball
bamboo banana banner bar barely bargain barrel base basic basket battle beach bean beauty because become
beef before begin behave behind believe below belt bench benefit best betray better between beyond bicycle
bid bike bind biology bird birth bitter black blade blame blanket blast bleak bless blind blood
blossom blouse blue blur blush board boat body boil bomb bone bonus book boost border boring
borrow boss bottom bounce box boy bracket brain brand brass brave bread breeze brick bridge brief
bright bring brisk broccoli broken bronze broom brother brown brush bubble buddy budget buffalo build bulb
bulk bullet bundle bunker burden burger burst bus business busy butter buyer buzz cabbage cabin cable
cactus cage cake call calm camera camp can canal cancel candy cannon canoe canvas canyon capable
capital captain car carbon card cargo carpet carry cart case cash casino castle casual cat catalog
catch category cattle caught cause caution cave ceiling celery cement census century cereal certain chair chalk
champion change chaos chapter charge chase chat cheap check cheese chef cherry chest chicken chief child
chimney choice choose chronic chuckle chunk churn cigar cinnamon circle citizen city civil claim clap clarify
claw clay clean clerk clever click client cliff climb clinic clip clock clog close cloth cloud
clown club clump cluster clutch coach coast coconut code coffee coil coin collect color column combine
come comfort comic common company concert conduct confirm congress connect consider control convince cook cool copper
copy coral core corn correct cost cotton couch country couple course cousin cover coyote crack cradle
craft cram crane crash crater crawl crazy cream credit creek crew cricket crime crisp critic crop
cross crouch crowd crucial cruel cruise crumble crunch crush cry crystal cube culture cup cupboard curious
current curtain curve cushion custom cute cycle dad damage damp dance danger daring dash daughter dawn
day deal debate debris decade december decide decline decorate decrease deer defense define defy degree delay
deliver demand demise denial dentist deny depart depend deposit depth deputy derive describe desert design desk
despair destroy detail detect develop device devote diagram dial diamond diary dice diesel diet differ digital
dignity dilemma dinner dinosaur direct dirt disagree discover disease dish dismiss disorder display distance divert divide
divorce dizzy doctor document dog doll dolphin domain donate donkey donor door dose double dove draft
dragon drama drastic draw dream dress drift drill drink drip drive drop drum dry duck dumb
dune during dust dutch duty dwarf dynamic eager eagle early earn earth easily east easy echo
ecology economy edge edit educate effort egg eight either elbow elder electric elegant element elephant elevator
elite else embark embody embrace emerge emotion employ empower empty enable enact end endless endorse enemy
energy enforce engage engine enhance enjoy enlist enough enrich enroll ensure enter entire entry envelope episode
equal equip era erase erode erosion error erupt escape essay essence estate eternal ethics evidence evil
evoke evolve exact example excess exchange excite exclude excuse execute exercise exhaust exhibit exile exist exit
exotic expand expect expire explain expose express extend extra eye eyebrow fabric face faculty fade faint
faith fall false fame family famous fan fancy fantasy farm fashion fat fatal father fatigue fault
favorite feature february federal fee feed feel female fence festival fetch fever few fiber fiction field
figure file film filter final find fine finger finish fire firm first fiscal fish fit fitness
fix flag flame flash flat flavor flee flight flip float flock floor flower fluid flush fly
foam focus fog foil fold follow food foot force forest forget fork fortune forum forward fossil
foster found fox fragile frame frequent fresh friend fringe frog front frost frown frozen fruit fuel
fun funny furnace fury future gadget gain galaxy gallery game gap garage garbage garden garlic garment
gas gasp gate gather gauge gaze general genius genre gentle genuine gesture ghost giant gift giggle
ginger giraffe girl give glad glance glare glass glide glimpse globe gloom glory glove glow glue
goat goddess gold good goose gorilla gospel gossip govern gown grab grace grain grant grape grass
gravity great green grid grief grit grocery group grow grunt guard guess guide guilt guitar gun
gym habit hair half hammer hamster hand happy harbor hard harsh harvest hat have hawk hazard
head health heart heavy hedgehog height hello helmet help hen hero hidden high hill hint hip
hire history hobby hockey hold hole holiday hollow home honey hood hope horn horror horse hospital
host hotel hour hover hub huge human humble humor hundred hungry hunt hurdle hurry hurt husband
hybrid ice icon idea identify idle ignore ill illegal illness image imitate immense immune impact impose
improve impulse inch include income increase index indicate indoor industry infant inflict inform inhale inherit initial
inject injury inmate inner innocent input inquiry insane insect inside inspire install intact interest into invest
invite involve iron island isolate issue item ivory jacket jaguar jar jazz jealous jeans jelly jewel
job join joke journey joy judge juice jump jungle junior junk just kangaroo keen keep ketchup
key kick kid kidney kind kingdom kiss kit kitchen kite kitten kiwi knee knife knock know
lab label labor ladder lady lake lamp language laptop large later latin laugh laundry lava law
lawn lawsuit layer lazy leader leaf learn leave lecture left leg legal legend leisure lemon lend
length lens leopard lesson letter level liar liberty library license life lift light like limb limit
link lion liquid list little live lizard load loan lobster local lock logic lonely long loop
lottery loud lounge love loyal lucky luggage lumber lunar lunch luxury lyrics machine mad magic magnet
maid mail main major make mammal man manage mandate mango mansion manual maple marble march margin
marine market marriage mask mass master match material math matrix matter maximum maze meadow mean measure
meat mechanic medal media melody melt member memory mention menu mercy merge merit merry mesh message
metal method middle midnight milk million mimic mind minimum minor minute miracle mirror misery miss mistake
mix mixed mixture mobile model modify mom moment monitor monkey monster month moon moral more morning
mosquito mother motion motor mountain mouse move movie much muffin mule multiply muscle museum mushroom music
must mutual myself mystery myth naive name napkin narrow nasty nation nature near neck need negative
neglect neither nephew nerve nest net network neutral never news next nice night noble noise nominee
noodle normal north nose notable note nothing notice novel now nuclear number nurse nut oak obey
object oblige obscure observe obtain obvious occur ocean october odor off offer office often oil okay
old olive olympic omit once one onion online only open opera opinion oppose option orange orbit
orchard order ordinary organ orient original orphan ostrich other outdoor outer output outside oval oven over
own owner oxygen oyster ozone pact paddle page pair palace palm panda panel panic panther paper
parade parent park parrot party pass patch path patient patrol pattern pause pave payment peace peanut
pear peasant pelican pen penalty pencil people pepper perfect permit person pet phone photo phrase physical
piano picnic picture piece pig pigeon pill pilot pink pioneer pipe pistol pitch pizza place planet
plastic plate play please pledge pluck plug plunge poem poet point polar pole police pond pony
pool popular portion position possible post potato pottery poverty powder power practice praise predict prefer prepare
present pretty prevent price pride primary print priority prison private prize problem process produce profit program
project promote proof property prosper protect proud provide public pudding pull pulp pulse pumpkin punch pupil
puppy purchase purity purpose purse push put puzzle pyramid quality quantum quarter question quick quit quiz
quote rabbit raccoon race rack radar radio rail rain raise rally ramp ranch random range rapid
rare rate rather raven raw razor ready real reason rebel rebuild recall receive recipe record recycle
reduce reflect reform refuse region regret regular reject relax release relief rely remain remember remind remove
render renew rent reopen repair repeat replace report require rescue resemble resist resource response result retire
retreat return reunion reveal review reward rhythm rib ribbon rice rich ride ridge rifle right rigid
ring riot ripple risk ritual rival river road roast robot robust rocket romance roof rookie room
rose rotate rough round route royal rubber rude rug rule run runway rural sad saddle sadness
safe sail salad salmon salon salt salute same sample sand satisfy satoshi sauce sausage save say
scale scan scare scatter scene scheme school science scissors scorpion scout scrap screen script scrub sea
search season seat second secret section security seed seek segment select sell seminar senior sense sentence
series service session settle setup seven shadow shaft shallow share shed shell sheriff shield shift shine
ship shiver shock shoe shoot shop short shoulder shove shrimp shrug shuffle shy sibling sick side
siege sight sign silent silk silly silver similar simple since sing siren sister situate six size
skate sketch ski skill skin skirt skull slab slam sleep slender slice slide slight slim slogan
slot slow slush small smart smile smoke smooth snack snake snap sniff snow soap soccer social
sock soda soft solar soldier solid solution solve someone song soon sorry sort soul sound soup
source south space spare spatial spawn speak special speed spell spend sphere spice spider spike spin
spirit split spoil sponsor spoon sport spot spray spread spring spy square squeeze squirrel stable stadium
staff stage stairs stamp stand start state stay steak steel stem step stereo stick still sting
stock stomach stone stool story stove strategy street strike strong struggle student stuff stumble style subject
submit subway success such sudden suffer sugar suggest suit summer sun sunny sunset super supply supreme
sure surface surge surprise surround survey suspect sustain swallow swamp swap swarm swear sweet swift swim
swing switch sword symbol symptom syrup system table tackle tag tail talent talk tank tape target
task taste tattoo taxi teach team tell ten tenant tennis tent term test text thank that
theme then theory there they thing this thought three thrive throw thumb thunder ticket tide tiger
tilt timber time tiny tip tired tissue title toast tobacco today toddler toe together toilet token
tomato tomorrow tone tongue tonight tool tooth top topic topple torch tornado tortoise toss total tourist
toward tower town toy track trade traffic tragic train transfer trap trash travel tray treat tree
trend trial tribe trick trigger trim trip trophy trouble truck true truly trumpet trust truth try
tube tuition tumble tuna tunnel turkey turn turtle twelve twenty twice twin twist two type typical
ugly umbrella unable unaware uncle uncover under undo unfair unfold unhappy uniform unique unit universe unknown
unlock until unusual unveil update upgrade uphold upon upper upset urban urge usage use used useful
useless usual utility vacant vacuum vague valid valley valve van vanish vapor various vast vault vehicle
velvet vendor venture venue verb verify version very vessel veteran viable vibrant vicious victory video view
village vintage violin virtual virus visa visit visual vital vivid vocal voice void volcano volume vote
voyage wage wagon wait walk wall walnut want warfare warm warrior wash wasp waste water wave
way wealth weapon wear weasel weather web wedding weekend weird welcome west wet whale what wheat
wheel when where whip whisper wide width wife wild will win window wine wing wink winner
winter wire wisdom wise wish witness wolf woman wonder wood wool word work world worry worth
wrap wreck wrestle wrist write wrong yard year yellow you young youth zebra zero zone zoo
`

/** Official 2048-word English BIP-39 wordlist (strictly sorted ASCII lowercase). */
export const BIP39_WORDLIST: ReadonlyArray<string> = BIP39_WORDS_RAW.trim().split(/\s+/)

const BIP39_INDEX = new Map<string, number>(BIP39_WORDLIST.map((word, index) => [word, index]))

export type CloseReason = "cancelled" | "expired" | "guess_limit" | "policy"

export type DeviceSummary = {
  readonly id: string
  readonly name?: string
  readonly role: string
}

export type PairingStatus =
  | { readonly state: "pending" }
  | { readonly state: "paired"; readonly device?: DeviceSummary }
  | { readonly state: CloseReason }

export interface HookContext {
  readonly id: string
  readonly codeHash: string
}

export interface PublishHook {
  readonly onUsed?: (device: DeviceSummary | undefined, ctx: HookContext) => Effect.Effect<void> | void
  readonly onClose?: (reason: CloseReason, ctx: HookContext) => Effect.Effect<void> | void
}

export interface IssueWordsOptions {
  readonly workerName?: string
  readonly publishHook?: PublishHook
  readonly onUsed?: PublishHook["onUsed"]
  readonly onClose?: PublishHook["onClose"]
}

export interface IssuedWordInvitation {
  readonly id: string
  readonly code: string
  readonly expires_in: number
  readonly workerOnly: boolean
  readonly workerName?: string
}

export interface ActiveInvitationInfo {
  readonly id: string
  readonly codeHash: string
  readonly workerOnly: boolean
  readonly workerName?: string
  readonly expiresAt: number
}

export type ConsumeHttpResult =
  | {
      readonly ok: true
      readonly id: string
      readonly codeHash: string
      readonly workerOnly: false
    }
  | {
      readonly ok: false
      readonly reason: "no_active_codes" | "just_redeemed" | "worker_only" | "invalid_code" | "guess_limit"
    }

export type ParseWordCodeResult =
  | {
      readonly ok: true
      readonly code: string
      readonly indices: readonly [number, number, number, number]
    }
  | {
      readonly ok: false
      readonly reason: "non_ascii" | "wrong_word_count" | "unknown_word"
      readonly pos?: number
    }

/**
 * Encodes the first (most-significant) 44 bits of 6 entropy bytes (defaults to OS CSPRNG)
 * into a canonical lowercase `-`-joined four-word BIP-39 pairing code.
 * Matches `p2p_pair::mp_encode_code` bit-for-bit.
 */
export function encodeWordCode(entropy?: Uint8Array): string {
  const bytes = entropy ?? randomBytes(6)
  if (bytes.byteLength < 6) {
    throw new RangeError("encodeWordCode requires at least 6 bytes of entropy")
  }
  const bits44 =
    ((BigInt(bytes[0]) << 40n) |
      (BigInt(bytes[1]) << 32n) |
      (BigInt(bytes[2]) << 24n) |
      (BigInt(bytes[3]) << 16n) |
      (BigInt(bytes[4]) << 8n) |
      BigInt(bytes[5])) >>
    4n
  const i0 = Number((bits44 >> 33n) & 0x7ffn)
  const i1 = Number((bits44 >> 22n) & 0x7ffn)
  const i2 = Number((bits44 >> 11n) & 0x7ffn)
  const i3 = Number(bits44 & 0x7ffn)
  return `${BIP39_WORDLIST[i0]}-${BIP39_WORDLIST[i1]}-${BIP39_WORDLIST[i2]}-${BIP39_WORDLIST[i3]}`
}

function isAsciiWs(code: number) {
  return code === 0x20 || code === 0x09 || code === 0x0d || code === 0x0a
}

function extractUrlSegment(input: string, loIn: number, hiIn: number): readonly [number, number] | undefined {
  let hasSlash = false
  let hasScheme = false
  let schemeEnd = 0
  for (let i = loIn; i < hiIn; i++) {
    const ch = input.charCodeAt(i)
    if (ch === 0x2f) hasSlash = true
    if (
      !hasScheme &&
      i + 2 < hiIn &&
      ch === 0x3a &&
      input.charCodeAt(i + 1) === 0x2f &&
      input.charCodeAt(i + 2) === 0x2f
    ) {
      hasScheme = true
      schemeEnd = i + 3
    }
  }
  if (!hasSlash) return [loIn, hiIn]

  let end = hiIn
  for (let j = loIn; j < end; j++) {
    const ch = input.charCodeAt(j)
    if (ch === 0x3f || ch === 0x23) {
      end = j
      break
    }
  }
  const minEnd = hasScheme && schemeEnd <= end ? schemeEnd : loIn
  while (end > minEnd && input.charCodeAt(end - 1) === 0x2f) {
    end--
  }
  let lastSlash = -1
  for (let k = loIn; k < end; k++) {
    if (input.charCodeAt(k) === 0x2f) lastSlash = k
  }
  if (lastSlash === -1) return undefined
  if (hasScheme && lastSlash < schemeEnd) return undefined
  return [lastSlash + 1, end]
}

/**
 * Parses and normalizes a four-word BIP-39 pairing code (or full `/auth/connect/<code>` URL when `allowUrl` is true).
 * Matches `p2p_pair::mp_parse_code_indices`.
 */
export function parseWordCode(input: string, options?: { readonly allowUrl?: boolean }): ParseWordCodeResult {
  const n = input.length
  for (let i = 0; i < n; i++) {
    if (input.charCodeAt(i) >= 0x80) return { ok: false, reason: "non_ascii" }
  }
  let lo = 0
  while (lo < n && isAsciiWs(input.charCodeAt(lo))) lo++
  let hi = n
  while (hi > lo && isAsciiWs(input.charCodeAt(hi - 1))) hi--
  if (lo >= hi) return { ok: false, reason: "wrong_word_count" }

  const allowUrl = options?.allowUrl ?? true
  let segLo = lo
  let segHi = hi
  if (allowUrl) {
    const seg = extractUrlSegment(input, lo, hi)
    if (seg === undefined) return { ok: false, reason: "wrong_word_count" }
    segLo = seg[0]
    segHi = seg[1]
  }

  let p = segLo
  let end = segHi
  while (p < end && isAsciiWs(input.charCodeAt(p))) p++
  while (end > p && isAsciiWs(input.charCodeAt(end - 1))) end--
  if (p >= end) return { ok: false, reason: "wrong_word_count" }

  const tokens: Array<string> = []
  let cur = p
  while (cur < end) {
    const ch = input.charCodeAt(cur)
    if (ch === 0x2d) return { ok: false, reason: "wrong_word_count" }
    if (isAsciiWs(ch)) {
      cur++
      continue
    }
    const start = cur
    while (cur < end && input.charCodeAt(cur) !== 0x2d && !isAsciiWs(input.charCodeAt(cur))) {
      cur++
    }
    if (tokens.length >= 4) return { ok: false, reason: "wrong_word_count" }
    tokens.push(input.slice(start, cur))
    if (cur < end && input.charCodeAt(cur) === 0x2d) {
      cur++
      if (cur >= end || input.charCodeAt(cur) === 0x2d || isAsciiWs(input.charCodeAt(cur))) {
        return { ok: false, reason: "wrong_word_count" }
      }
    }
  }
  if (tokens.length !== 4) return { ok: false, reason: "wrong_word_count" }

  const words: [string, string, string, string] = ["", "", "", ""]
  const indices: [number, number, number, number] = [0, 0, 0, 0]
  for (let i = 0; i < 4; i++) {
    const lowered = tokens[i].toLowerCase()
    if (lowered.length < 3 || lowered.length > 8 || !/^[a-z]+$/.test(lowered)) {
      return { ok: false, reason: "unknown_word", pos: i }
    }
    const idx = BIP39_INDEX.get(lowered)
    if (idx === undefined) return { ok: false, reason: "unknown_word", pos: i }
    words[i] = lowered
    indices[i] = idx
  }
  return { ok: true, code: words.join("-"), indices }
}

/**
 * Computes `SHA-256("opencode-pair.v1.code-hash" || 0x00 || canonicalCode)` as lowercase hex.
 * Matches `p2p_pair::mp_code_hash`.
 */
export function hashWordCode(canonicalCode: string): string {
  return createHash("sha256").update(CODE_HASH_DOMAIN).update(Buffer.from([0])).update(canonicalCode).digest("hex")
}

/**
 * Canonicalizes a valid four-word pairing code to lowercase `-`-joined form so `Accept: text/html`
 * redirects work even for space-separated or mixed-case words. Non-word inputs (such as legacy codes)
 * are returned unchanged. Never mutates guess counters.
 */
export function normalizeCodeForRedirect(rawCode: string): string {
  const parsed = parseWordCode(rawCode, { allowUrl: false })
  return parsed.ok ? parsed.code : rawCode
}

export interface Interface {
  /** Legacy flag-off pairing code (16-byte base64url, 5-min TTL, no guess limits). */
  readonly issue: () => Effect.Effect<{ readonly code: string; readonly expires_in: number }>
  /** Explicit alias for legacy flag-off pairing code issuance. */
  readonly issueLegacy: () => Effect.Effect<{ readonly code: string; readonly expires_in: number }>
  /** Legacy flag-off pairing code consumption (no guess limits). */
  readonly consume: (code: string) => Effect.Effect<boolean>
  /** Issues a Devices Phase 1 four-word BIP-39 pairing invitation (bounded to 8 active). */
  readonly issueWords: (options?: IssueWordsOptions) => Effect.Effect<IssuedWordInvitation>
  /**
   * Redeems a four-word code over HTTP `GET /auth/connect/:code`.
   * Normalizes separators/case, enforces server-wide 10-miss burn, ignores `just-redeemed`
   * codes for 60s, and refuses `workerOnly` invitations without consuming or counting misses.
   */
  readonly consumeHttp: (rawCode: string, device?: DeviceSummary) => Effect.Effect<ConsumeHttpResult>
  /**
   * Marks an active invitation redeemed by P2P (`opencode-pair/1`) so HTTP `/auth/connect`
   * cannot redeem it afterwards and racing HTTP requests hit `just-redeemed`.
   */
  readonly consumeP2p: (id: string, device: DeviceSummary) => Effect.Effect<boolean>
  /** Attaches or updates the paired device summary on an already-paired terminal status. */
  readonly setPairedDevice: (id: string, device: DeviceSummary) => Effect.Effect<void>
  /** Cancels a single active invitation, records terminal status, and invokes its `onClose` hook. */
  readonly cancel: (id: string, reason?: CloseReason) => Effect.Effect<boolean>
  /** Cancels every active invitation (e.g. live `experimental.server.pair: deny` policy flip). */
  readonly cancelAll: (reason?: CloseReason) => Effect.Effect<number>
  /** Returns current or retained terminal status for an invitation id. */
  readonly status: (id: string) => Effect.Effect<PairingStatus | undefined>
  /** Looks up metadata for an active invitation without consuming it. */
  readonly get: (id: string) => Effect.Effect<ActiveInvitationInfo | undefined>
  /** Canonicalizes valid four-word codes for HTML redirects without touching miss counters. */
  readonly normalizeCodeForRedirect: (rawCode: string) => string
  /** Current number of active four-word invitations (after pruning expired). */
  readonly activeCount: () => Effect.Effect<number>
  /** Current server-wide miss counter (after pruning expired). */
  readonly missCount: () => Effect.Effect<number>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ServerPairing") {}

interface ActiveInvitation {
  readonly id: string
  readonly codeHash: string
  readonly workerOnly: boolean
  readonly workerName?: string
  readonly expiresAt: number
  readonly onUsed?: PublishHook["onUsed"]
  readonly onClose?: PublishHook["onClose"]
}

interface TerminalEntry {
  status: PairingStatus
  readonly expiresAt: number
}

// Codes are inserted via Cache.set and removed via invalidateWhen, so the lookup never runs.
const noLookup = () => Effect.die(new Error("ServerPairing cache must be used via set/invalidateWhen, never get"))

function runHook(thunk: () => Effect.Effect<void> | void): Effect.Effect<void> {
  return Effect.suspend(() => {
    try {
      const result = thunk()
      if (Effect.isEffect(result)) {
        return result.pipe(Effect.catchCause(() => Effect.void))
      }
      return Effect.void
    } catch {
      return Effect.void
    }
  })
}

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const legacyCache = yield* Cache.make<string, true>({ capacity: 1_000, lookup: noLookup, timeToLive: TTL })

    const active = new Map<string, ActiveInvitation>()
    const byCodeHash = new Map<string, ActiveInvitation>()
    const justRedeemed = new Map<string, number>()
    const terminal = new Map<string, TerminalEntry>()
    let misses = 0

    const prune = (now: number): Effect.Effect<void> =>
      Effect.gen(function* () {
        const expired: Array<ActiveInvitation> = []
        for (const inv of active.values()) {
          if (inv.expiresAt <= now) {
            expired.push(inv)
          }
        }
        for (const inv of expired) {
          active.delete(inv.id)
          if (byCodeHash.get(inv.codeHash)?.id === inv.id) {
            byCodeHash.delete(inv.codeHash)
          }
          terminal.set(inv.id, { status: { state: "expired" }, expiresAt: now + TERMINAL_STATUS_TTL_MS })
        }
        if (active.size === 0) {
          misses = 0
        }
        for (const [hash, exp] of justRedeemed) {
          if (exp <= now) justRedeemed.delete(hash)
        }
        for (const [id, entry] of terminal) {
          if (entry.expiresAt <= now) terminal.delete(id)
        }
        for (const inv of expired) {
          if (inv.onClose) {
            const onClose = inv.onClose
            yield* runHook(() => onClose("expired", { id: inv.id, codeHash: inv.codeHash }))
          }
        }
      })

    const issueLegacy = Effect.fn("ServerPairing.issueLegacy")(function* () {
      const code = randomBytes(16).toString("base64url")
      yield* Cache.set(legacyCache, code, true)
      return { code, expires_in: TTL_SECONDS }
    })

    return Service.of({
      issue: issueLegacy,
      issueLegacy,
      consume: Effect.fn("ServerPairing.consume")(function* (code) {
        return yield* Cache.invalidateWhen(legacyCache, code, () => true)
      }),
      issueWords: Effect.fn("ServerPairing.issueWords")(function* (options) {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)

        const evicted: Array<ActiveInvitation> = []
        while (active.size >= MAX_ACTIVE_CODES) {
          const oldestId = active.keys().next().value
          if (oldestId === undefined) break
          const oldest = active.get(oldestId)
          active.delete(oldestId)
          if (oldest) {
            if (byCodeHash.get(oldest.codeHash)?.id === oldest.id) {
              byCodeHash.delete(oldest.codeHash)
            }
            terminal.set(oldest.id, { status: { state: "cancelled" }, expiresAt: now + TERMINAL_STATUS_TTL_MS })
            evicted.push(oldest)
          }
        }

        let code = encodeWordCode()
        let codeHash = hashWordCode(code)
        while (byCodeHash.has(codeHash)) {
          code = encodeWordCode()
          codeHash = hashWordCode(code)
        }

        const id = `pair_${randomBytes(12).toString("base64url")}`
        const workerName = options?.workerName !== undefined && options.workerName.length > 0 ? options.workerName : undefined
        const workerOnly = workerName !== undefined
        const onUsed = options?.onUsed ?? options?.publishHook?.onUsed
        const onClose = options?.onClose ?? options?.publishHook?.onClose

        const invitation: ActiveInvitation = {
          id,
          codeHash,
          workerOnly,
          workerName,
          expiresAt: now + TTL_MS,
          onUsed,
          onClose,
        }
        active.set(id, invitation)
        byCodeHash.set(codeHash, invitation)

        for (const inv of evicted) {
          if (inv.onClose) {
            const cb = inv.onClose
            yield* runHook(() => cb("cancelled", { id: inv.id, codeHash: inv.codeHash }))
          }
        }

        return {
          id,
          code,
          expires_in: TTL_SECONDS,
          workerOnly,
          ...(workerName !== undefined ? { workerName } : {}),
        }
      }),
      consumeHttp: Effect.fn("ServerPairing.consumeHttp")(function* (rawCode, device) {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)

        const parsed = parseWordCode(rawCode, { allowUrl: false })
        if (parsed.ok) {
          const codeHash = hashWordCode(parsed.code)
          if (justRedeemed.has(codeHash)) {
            return { ok: false, reason: "just_redeemed" } as const
          }
          const inv = byCodeHash.get(codeHash)
          if (inv !== undefined) {
            if (inv.workerOnly) {
              return { ok: false, reason: "worker_only" } as const
            }
            active.delete(inv.id)
            byCodeHash.delete(codeHash)
            justRedeemed.set(codeHash, now + JUST_REDEEMED_TTL_MS)
            misses = 0
            const pairedStatus: PairingStatus =
              device !== undefined ? { state: "paired", device } : { state: "paired" }
            terminal.set(inv.id, { status: pairedStatus, expiresAt: now + TERMINAL_STATUS_TTL_MS })
            if (inv.onUsed) {
              const onUsed = inv.onUsed
              yield* runHook(() => onUsed(device, { id: inv.id, codeHash }))
            }
            return { ok: true, id: inv.id, codeHash, workerOnly: false } as const
          }
        }

        if (active.size === 0) {
          return { ok: false, reason: "no_active_codes" } as const
        }

        misses += 1
        if (misses >= MAX_MISSES) {
          const burned = [...active.values()]
          active.clear()
          byCodeHash.clear()
          misses = 0
          for (const inv of burned) {
            terminal.set(inv.id, { status: { state: "guess_limit" }, expiresAt: now + TERMINAL_STATUS_TTL_MS })
          }
          for (const inv of burned) {
            if (inv.onClose) {
              const onClose = inv.onClose
              yield* runHook(() => onClose("guess_limit", { id: inv.id, codeHash: inv.codeHash }))
            }
          }
          return { ok: false, reason: "guess_limit" } as const
        }

        return { ok: false, reason: "invalid_code" } as const
      }),
      consumeP2p: Effect.fn("ServerPairing.consumeP2p")(function* (id, device) {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)

        const inv = active.get(id)
        if (inv === undefined) return false

        active.delete(id)
        if (byCodeHash.get(inv.codeHash)?.id === id) {
          byCodeHash.delete(inv.codeHash)
        }
        justRedeemed.set(inv.codeHash, now + JUST_REDEEMED_TTL_MS)
        misses = 0
        terminal.set(id, { status: { state: "paired", device }, expiresAt: now + TERMINAL_STATUS_TTL_MS })

        if (inv.onUsed) {
          const onUsed = inv.onUsed
          yield* runHook(() => onUsed(device, { id: inv.id, codeHash: inv.codeHash }))
        }
        return true
      }),
      setPairedDevice: Effect.fn("ServerPairing.setPairedDevice")(function* (id, device) {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)
        const entry = terminal.get(id)
        if (entry !== undefined && entry.status.state === "paired") {
          entry.status = { state: "paired", device }
        }
      }),
      cancel: Effect.fn("ServerPairing.cancel")(function* (id, reason = "cancelled") {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)

        const inv = active.get(id)
        if (inv === undefined) return false

        active.delete(id)
        if (byCodeHash.get(inv.codeHash)?.id === id) {
          byCodeHash.delete(inv.codeHash)
        }
        if (active.size === 0) {
          misses = 0
        }
        terminal.set(id, { status: { state: reason }, expiresAt: now + TERMINAL_STATUS_TTL_MS })

        if (inv.onClose) {
          const onClose = inv.onClose
          yield* runHook(() => onClose(reason, { id: inv.id, codeHash: inv.codeHash }))
        }
        return true
      }),
      cancelAll: Effect.fn("ServerPairing.cancelAll")(function* (reason = "policy") {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)

        const all = [...active.values()]
        active.clear()
        byCodeHash.clear()
        misses = 0

        for (const inv of all) {
          terminal.set(inv.id, { status: { state: reason }, expiresAt: now + TERMINAL_STATUS_TTL_MS })
        }
        for (const inv of all) {
          if (inv.onClose) {
            const onClose = inv.onClose
            yield* runHook(() => onClose(reason, { id: inv.id, codeHash: inv.codeHash }))
          }
        }
        return all.length
      }),
      status: Effect.fn("ServerPairing.status")(function* (id) {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)
        if (active.has(id)) return { state: "pending" } as const
        return terminal.get(id)?.status
      }),
      get: Effect.fn("ServerPairing.get")(function* (id) {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)
        const inv = active.get(id)
        if (inv === undefined) return undefined
        return {
          id: inv.id,
          codeHash: inv.codeHash,
          workerOnly: inv.workerOnly,
          ...(inv.workerName !== undefined ? { workerName: inv.workerName } : {}),
          expiresAt: inv.expiresAt,
        }
      }),
      normalizeCodeForRedirect,
      activeCount: Effect.fn("ServerPairing.activeCount")(function* () {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)
        return active.size
      }),
      missCount: Effect.fn("ServerPairing.missCount")(function* () {
        const now = yield* Clock.currentTimeMillis
        yield* prune(now)
        return misses
      }),
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [] })

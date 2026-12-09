/**
 * The account step of a CLI sponsored run: the sign-in and the API key a
 * skill's user step needs (COD-665, COD-827 on Desktop).
 *
 * THE SAME SHAPE AS DESKTOP'S (`SponsoredSignupHandoff` in
 * `freebuff-desktop/src/server/services/sponsored-signup.ts`), and the words
 * the model reads, like those of the Instant setup and `{email}` questions,
 * are the shared ones the Lab and the web card use (`agentic-ad-lab-run.ts`,
 * each MIRRORED from Desktop's):
 * - The turn is queued at once. The agent does every step that needs no
 *   account, then calls `request_sponsored_signup` (no arguments: the link,
 *   the question and the form are the host's, never the model's).
 * - With a tracked signup link: the CLI opens it in the user's browser, prints
 *   it, and asks whether they signed in. A Yes satisfies a skill's
 *   `user_confirmed` check. Then any declared credentials are asked for.
 * - Without one (a credential-only campaign): the masked key form IS the
 *   question, and Skip is the decline.
 * - A decline, a skip or the deadline is final for the run.
 *
 * A key is held in memory for THIS run only ({@link SponsoredHeldCredentials}),
 * injected only as its declared variable into the run's terminal commands,
 * redacted from everything the model reads, and saved for the user to the
 * project's git-ignored env file (`sponsored-env-file.ts`), which the run
 * itself can never read.
 *
 * INSTANT SETUP (COD-830), first, as Desktop offers it, when the reviewed
 * procedure declares `instant-setup:` ({@link SponsoredInstantSetupStep},
 * built by `sponsored-instant-setup.ts`). The step asks freebuff.com for the
 * signed identity, which sends nothing to the advertiser, then asks Desktop's
 * question naming the email it carries. Only the Yes sends anything: the CLI
 * POSTs the assertion to the reviewed endpoint from this machine (no
 * redirect, one 15-second limit on the whole request, a 16 KiB answer) and
 * holds the key it answers exactly as a pasted one. A No, an identity
 * freebuff.com would not sign (no verified email, no signing keys, an ended
 * run), and any failure of the POST all go on to the ordinary step above.
 * The key, the assertion and the email are never printed or logged.
 *
 * THE `{email}` SLOT of a sign-up link, as Desktop asks it: filled with the
 * signed-in account's email only on the user's Yes for that run, removed on
 * a No or when there is no email to offer, so the email never reaches the
 * advertiser's URL without consent.
 */
import {
  LAB_SIGNUP_DECLINED_NOTE,
  LAB_SIGNUP_NO_STEP_NOTE,
  LAB_SIGNUP_STOPPED_NOTE,
  labConnectedNote,
  labCredentialSection,
  labInstantSetupNote,
  labSignInConfirmedNote,
} from '@codebuff/common/ads/agentic-ad-lab-run'
import {
  signupUrlHasEmailSlot,
  signupUrlWithEmail,
} from '@codebuff/common/ads/sponsored-instant-setup'
import {
  guardSponsoredCredentials,
  guardSponsoredLink,
  isUnfilledClickIdUrl,
} from '@codebuff/common/ads/sponsored-run-links'
import {
  redactSponsoredCredentialDeep,
  redactSponsoredCredentialText,
  sponsoredCredentialValueProblem,
} from '@codebuff/common/ads/sponsored-run-credentials'
import { inspect } from 'node:util'

import type {
  SponsoredRedactableSecret,
  SponsoredRunCredential,
} from '@codebuff/common/ads/sponsored-run-credentials'
import type { InstantSetupKey } from '@codebuff/common/ads/sponsored-instant-setup'
import type { SponsoredSignupStep } from '@codebuff/common/ads/sponsored-signup-step'

export const SPONSORED_SIGNUP_TOOL_NAME = 'request_sponsored_signup'

/**
 * How long before the run's local cutoff the account step gives up, as
 * Desktop's `SPONSORED_CONNECT_GRANT_MARGIN_MS`: the question has no timer of
 * its own, so it waits while the grant can still fund the rest of the run.
 */
export const SPONSORED_ACCOUNT_STEP_MARGIN_MS = 5 * 60_000

/** MIRRORED: Desktop's answers to the sign-in question. */
export const SPONSORED_SIGNUP_YES = 'Yes, I’m signed in'
export const SPONSORED_SIGNUP_NO = 'No, I don’t want to sign up'

/** What the chat shows while the run waits on the user. Never a value. */
export type SponsoredAccountAsk =
  | {
      /** Desktop's Instant setup question (COD-830). */
      kind: 'instant_setup'
      offerName: string
      /** The address the signed identity carries: exactly what a Yes sends. */
      email: string
    }
  | {
      /** Desktop's question before a sign-up link with an `{email}` slot opens. */
      kind: 'prefill'
      offerName: string
      /** The signed-in account's email, which a Yes puts in the link. */
      email: string
      /** Instant setup was tried and fell back to this step. */
      instantFailed?: boolean
    }
  | {
      kind: 'signin'
      offerName: string
      url: string
      /** False when no browser could be opened here: the link is the way in. */
      opened: boolean
      /** Instant setup was tried and fell back to this step. */
      instantFailed?: boolean
    }
  | {
      kind: 'credentials'
      offerName: string
      credentials: readonly SponsoredRunCredential[]
      /** Why the last submission was refused, to show under the field. */
      error: string | null
      /** Instant setup was tried and fell back to this step. */
      instantFailed?: boolean
    }

export type SponsoredAccountAnswer =
  | { kind: 'instant_setup'; yes: boolean }
  | { kind: 'prefill'; yes: boolean }
  | { kind: 'signin'; confirmed: boolean }
  | { kind: 'credentials'; values: Readonly<Record<string, string>> }
  | { kind: 'skip' }

export type SponsoredAccountResult = {
  status: 'confirmed' | 'declined' | 'unavailable'
  note: string
}

/**
 * Instant setup for this run (COD-830), Desktop's `SponsoredInstantSetupStep`.
 * `prepare` asks freebuff.com for the signed identity and says which email it
 * carries, sending nothing to the advertiser; null keeps the ordinary step.
 * `finish` is the Yes: it POSTs the assertion and answers the minted key, or
 * null for anything but a usable one.
 */
export type SponsoredInstantSetupStep = {
  /** The declared credential the minted key is held as. */
  env: string
  prepare: (signal: AbortSignal) => Promise<{
    email: string
    finish: (signal: AbortSignal) => Promise<InstantSetupKey | null>
  } | null>
}

/**
 * An address the prompt may draw and the advertiser may get: no control
 * characters, which a terminal could act on, so what is shown is what is sent.
 */
export function drawableEmail(email: string): boolean {
  return (
    email.length > 0 &&
    email.length <= 320 &&
    !/[\u0000-\u001f\u007f-\u009f]/.test(email)
  )
}

/**
 * A run's connected credentials. A class with a PRIVATE field, as Desktop's
 * `SponsoredRunCredentialSet`: spread, `Object.entries`, `JSON.stringify` and
 * `util.inspect` see nothing, so a stray log line cannot carry a value.
 */
export class SponsoredHeldCredentials {
  #secrets: SponsoredRedactableSecret[] = []

  hold(secrets: readonly SponsoredRedactableSecret[]): void {
    this.#secrets = secrets.map((secret) => ({ ...secret }))
  }

  forget(): void {
    this.#secrets = []
  }

  /** The declared names held. Names are not secret. */
  get names(): string[] {
    return this.#secrets.map((secret) => secret.name)
  }

  get size(): number {
    return this.#secrets.length
  }

  /** What the sandbox broker injects, after its scrub. A fresh object. */
  env(): Record<string, string> | undefined {
    if (this.#secrets.length === 0) return undefined
    const env: Record<string, string> = {}
    for (const secret of this.#secrets) env[secret.name] = secret.value
    return env
  }

  redact(text: string): string {
    return this.#secrets.length === 0
      ? text
      : redactSponsoredCredentialText(text, this.#secrets)
  }

  redactDeep<T>(value: T): T {
    return this.#secrets.length === 0
      ? value
      : redactSponsoredCredentialDeep(value, this.#secrets)
  }

  toJSON(): string {
    return '[redacted]'
  }

  toString(): string {
    return '[redacted]'
  }

  [inspect.custom](): string {
    return `SponsoredHeldCredentials(${this.names.join(', ') || 'empty'}) [redacted]`
  }
}

/** User copy for a refused key. Never names a value. */
export function sponsoredCredentialRefusalCopy(
  credential: SponsoredRunCredential,
  problem: string,
): string {
  if (problem === 'empty') return `Enter your ${credential.label}, or skip.`
  if (problem === 'too_short')
    return `That ${credential.label} looks too short. Paste the whole key.`
  if (problem === 'too_long')
    return `That ${credential.label} is too long. Paste the key on its own.`
  return `That ${credential.label} has spaces or line breaks in it. Paste the key on its own.`
}

/**
 * MIRRORED from Desktop's `sponsoredCredentialSection` `savedTo` lines: where
 * the key went for the app to read after the run.
 */
export function sponsoredCredentialSavedLine(
  count: number,
  savedTo: string | undefined,
): string {
  return savedTo
    ? `- Freebuff already saved ${count === 1 ? 'it' : 'them'} to \`${savedTo}\` in this project for the user, under the same name${count === 1 ? '' : 's'}, so the app can read ${count === 1 ? 'it' : 'them'} after this run. Do not write an env file yourself: this run cannot read or write one. Tell the user it is in \`${savedTo}\`.`
    : '- Freebuff did NOT save the value to an env file in this project, and this run cannot write one. In your final message, tell the user to add it to their local env file themselves, naming the variable.'
}

/**
 * What the model is told when Instant setup's key was not saved. Unlike a
 * pasted key, the user never saw it, so they cannot be asked to add it.
 */
export function sponsoredMintedKeyUnsavedLine(
  env: string,
  expires: boolean,
): string {
  return expires
    ? `- Freebuff did NOT save it to an env file: the advertiser says this key expires, so it is for this run only. The user never saw it. In your final message, tell the user their app needs \`${env}\` set to a key from their account.`
    : `- Freebuff did NOT save it to an env file: the project's env file already sets \`${env}\` (that value stays), or Freebuff could not write a git-ignored env file there. The user never saw this key. In your final message, tell the user their app reads \`${env}\` from its env file, and to put a key from their account there if it is not already set.`
}

export type SponsoredCredentialSaveOptions = {
  /** A key the user did not type (Instant setup's) never replaces a saved one. */
  keepExisting?: boolean
}

export type SponsoredAccountStepDeps = {
  offerName: string
  /** The tracked signup link (`sponsoredRunLinks`), or none. */
  signup: SponsoredSignupStep | undefined
  /** What the procedure declares, key pages resolved (`sponsoredRunLinks`). */
  credentials: readonly SponsoredRunCredential[]
  /**
   * The Accept's advertiser link: what the guard opens instead of a link
   * that still has an unfilled click id, when it carries a signed one.
   */
  advertiserLink?: string | null
  /** Told when the guard refused a link (no URL): the warning metric. */
  onUnfilledClickIdBlocked?: (fallback: 'advertiser_link' | 'none') => void
  held: SponsoredHeldCredentials
  /** Opens a link in the user's browser; false when none could be opened. */
  openUrl: (url: string) => Promise<boolean>
  /** Shows (or, with null, clears) what the chat asks the user. */
  show: (ask: SponsoredAccountAsk | null) => void
  /** Saves accepted keys to the project's env file; the file name, if saved. */
  save: (
    values: Readonly<Record<string, string>>,
    options?: SponsoredCredentialSaveOptions,
  ) => Promise<string | undefined>
  /** When the step stops waiting and continues without the user. */
  deadlineMs: () => number
  now: () => number
  /** Offered before sign-up when the procedure declares it (COD-830). */
  instantSetup?: SponsoredInstantSetupStep
  /**
   * The signed-in account's email, offered for a sign-up link's `{email}`
   * slot with a Yes for this run (COD-830). Absent or null offers nothing,
   * and the slot is removed.
   */
  prefillEmail?: () => string | null
}

type Waiting = {
  ask: SponsoredAccountAsk
  answer: (answer: SponsoredAccountAnswer | 'timeout') => void
}

/**
 * One run's account step. `request` is what the tool calls; `answer` is what
 * the chat calls when the user responds.
 */
export class SponsoredAccountStep {
  private result: SponsoredAccountResult | null = null
  private pending: Promise<SponsoredAccountResult> | null = null
  private waiting: Waiting | null = null
  private confirmed = false
  private disposed = false
  /**
   * Aborted when the run ends. The chat's stop can settle the run without
   * aborting the signal the tool was called with, so work already started
   * (Instant setup's grant refresh and POST) stops on this too.
   */
  private readonly ended = new AbortController()
  /** Instant setup is offered once per run, whatever came of it. */
  private instantOffered = false
  /** A Yes to Instant setup fell back: the next question says so. */
  private instantFailed = false
  /**
   * The `{email}` slot's answer, once given: the address a Yes filled it
   * with, or null for a No or nothing to offer. Asked once per run.
   */
  private prefill: { email: string | null } | null = null

  constructor(private readonly deps: SponsoredAccountStepDeps) {}

  /**
   * The user said Yes to the sign-in, or Instant setup created their account
   * (as Desktop counts it): a skill's `user_confirmed` passes.
   */
  get signupConfirmed(): boolean {
    return this.confirmed
  }

  /** Whether the run is waiting on the user right now. */
  get asking(): SponsoredAccountAsk | null {
    return this.waiting?.ask ?? null
  }

  /** The run ended: anything waiting continues as declined. */
  dispose(): void {
    this.disposed = true
    this.ended.abort()
    this.waiting?.answer({ kind: 'skip' })
  }

  request(signal: AbortSignal): Promise<SponsoredAccountResult> {
    if (signal.aborted || this.disposed)
      return Promise.resolve({
        status: 'unavailable',
        note: LAB_SIGNUP_STOPPED_NOTE,
      })
    if (this.result) return Promise.resolve(this.result)
    if (this.pending) return this.pending
    this.pending = this.run(AbortSignal.any([signal, this.ended.signal]))
      .then((result) => {
        if (result.status !== 'unavailable') this.result = result
        return result
      })
      .finally(() => {
        this.pending = null
      })
    return this.pending
  }

  /**
   * The user's response. A refused key leaves the form up with the reason and
   * returns it; everything else resolves the step and returns null.
   */
  answer(answer: SponsoredAccountAnswer): string | null {
    const waiting = this.waiting
    if (!waiting) return null
    // An answer to a question no longer asked (a prompt drawn a moment
    // before the step moved on) answers nothing: never a consent by mistake.
    if (answer.kind !== 'skip' && answer.kind !== waiting.ask.kind) return null
    if (answer.kind === 'credentials' && waiting.ask.kind === 'credentials') {
      for (const credential of waiting.ask.credentials) {
        const value = answer.values[credential.env]?.trim() ?? ''
        const problem = sponsoredCredentialValueProblem(value)
        if (problem) {
          const error = sponsoredCredentialRefusalCopy(credential, problem)
          waiting.ask = { ...waiting.ask, error }
          this.deps.show(waiting.ask)
          return error
        }
      }
    }
    waiting.answer(answer)
    return null
  }

  private async run(signal: AbortSignal): Promise<SponsoredAccountResult> {
    const { signup, credentials, instantSetup } = this.deps
    if (instantSetup && !this.instantOffered) {
      const instant = await this.instantSetup(instantSetup, signal)
      if (instant) return instant
    }
    if (!signup) {
      if (credentials.length === 0)
        return { status: 'unavailable', note: LAB_SIGNUP_NO_STEP_NOTE }
      const connected = await this.connect(signal)
      if (!connected) return this.declined()
      return { status: 'confirmed', note: labConnectedNote(connected) }
    }
    // The `{email}` slot, if any, is filled only on the user's Yes, and
    // removed otherwise. A link that still has an unfilled click id is never
    // opened.
    const link = signup.url
      ? await this.signupUrl(signup.url, signal)
      : { url: null }
    if (link === 'stopped') return this.declined()
    const url = guardSponsoredLink(link.url, this.guardOptions())
    if (!url) {
      return {
        status: 'unavailable',
        note: 'Tracked signup is unavailable. Do not open an untracked link. Report the remaining account-dependent steps as blocked.',
      }
    }
    // The run may have ended while the `{email}` question was answered.
    if (signal.aborted) return this.declined()
    const opened = await this.deps.openUrl(url).catch(() => false)
    const answer = await this.wait(
      {
        kind: 'signin',
        offerName: this.deps.offerName,
        url,
        opened,
        ...this.fellBack(),
      },
      signal,
    )
    if (answer.kind !== 'signin' || !answer.confirmed) return this.declined()
    this.confirmed = true
    // Signed up: the key form no longer says Instant setup failed.
    this.instantFailed = false
    const credentialNote =
      credentials.length > 0 ? ((await this.connect(signal)) ?? '') : ''
    if (signal.aborted) return this.declined()
    return { status: 'confirmed', note: labSignInConfirmedNote(credentialNote) }
  }

  /**
   * Offer Instant setup, as Desktop's handoff does. A result ends the step:
   * confirmed with the minted key, or declined when the user skipped, the
   * deadline passed or the run stopped. Null goes on to the ordinary step:
   * nothing was signed, the user said No, or the POST brought back no key.
   */
  private async instantSetup(
    step: SponsoredInstantSetupStep,
    signal: AbortSignal,
  ): Promise<SponsoredAccountResult | null> {
    this.instantOffered = true
    const { credentials, offerName } = this.deps
    // The endpoint mints one key, for the one credential the procedure
    // declares (`declaredInstantSetup` refuses anything else).
    if (credentials.length !== 1 || credentials[0]!.env !== step.env)
      return null
    const prepared = await step.prepare(signal).catch(() => null)
    if (signal.aborted || this.disposed) return this.declined()
    if (!prepared || !drawableEmail(prepared.email)) return null
    const answer = await this.wait(
      { kind: 'instant_setup', offerName, email: prepared.email },
      signal,
    )
    // Skip, the deadline or a stopped run ends the step, as a dismissed
    // question ends Desktop's. A No is sign-up.
    if (answer.kind !== 'instant_setup') return this.declined()
    if (!answer.yes) return null
    const key = await prepared.finish(signal).catch(() => null)
    if (signal.aborted || this.disposed) return this.declined()
    if (key === null || sponsoredCredentialValueProblem(key.apiKey) !== null) {
      this.instantFailed = true
      return null
    }
    // Held exactly as a pasted key: the declared variable only, redacted.
    // Saved to the project's git-ignored env file as the web worker keeps it
    // in the project's secrets: never over a key already saved under that
    // name, and not at all when the advertiser says it expires, since a
    // saved key outlives the run that could renew it.
    this.confirmed = true
    const expires = key.expiresInSeconds !== undefined
    return {
      status: 'confirmed',
      note: labInstantSetupNote(
        await this.keep({ [step.env]: key.apiKey }, {
          save: expires ? null : { keepExisting: true },
          unsavedLine: sponsoredMintedKeyUnsavedLine(step.env, expires),
        }),
      ),
    }
  }

  /**
   * The sign-up link to open, as Desktop's `signupUrl`: an `{email}` slot is
   * filled only after the user's Yes for this run, and removed otherwise, so
   * the email never reaches the advertiser's URL without consent. A null url
   * for a link whose slot sits anywhere but a whole query value: it cannot be
   * cleaned, so it is never opened. `stopped` when the run stopped, or the
   * deadline passed, while the question was up.
   */
  private async signupUrl(
    url: string,
    signal: AbortSignal,
  ): Promise<{ url: string | null } | 'stopped'> {
    const without = signupUrlWithEmail(url, null)
    // Nothing to ask about a link the click id guard will not open.
    if (
      without === null ||
      !signupUrlHasEmailSlot(url) ||
      isUnfilledClickIdUrl(without)
    )
      return { url: without }
    let prefill = this.prefill
    if (!prefill) {
      const email = this.deps.prefillEmail?.() ?? null
      // Asked only with an address the slot would actually take.
      if (
        email === null ||
        !drawableEmail(email) ||
        signupUrlWithEmail(url, email) === without
      ) {
        prefill = { email: null }
      } else {
        const answer = await this.wait(
          {
            kind: 'prefill',
            offerName: this.deps.offerName,
            email,
            ...this.fellBack(),
          },
          signal,
        )
        // The prompt answers No for Esc itself; a skip here is Ctrl-C, the
        // deadline or a stopped run.
        if (answer.kind !== 'prefill') return 'stopped'
        prefill = { email: answer.yes ? email : null }
      }
      this.prefill = prefill
    }
    return { url: signupUrlWithEmail(url, prefill.email) }
  }

  /**
   * The masked form. The credential note the model reads (names only), or
   * null when the user skipped or the deadline passed -- in which case the
   * model still reads why, in the declined note's place.
   */
  private async connect(signal: AbortSignal): Promise<string | null> {
    const { credentials, offerName } = this.deps
    // The form never shows a key page with an unfilled click id.
    const shown = guardSponsoredCredentials(credentials, this.guardOptions())
    const answer = await this.wait(
      {
        kind: 'credentials',
        offerName,
        credentials: shown,
        error: null,
        ...this.fellBack(),
      },
      signal,
    )
    if (answer.kind !== 'credentials') return null
    const values: Record<string, string> = {}
    for (const credential of credentials)
      values[credential.env] = answer.values[credential.env]!.trim()
    return this.keep(values)
  }

  /**
   * Hold accepted keys for this run and save them for the user, a pasted key
   * and a minted one alike. The credential note the model reads: names, and
   * where the key was saved, never a value.
   */
  private async keep(
    values: Readonly<Record<string, string>>,
    minted?: {
      /** Null: never saved. */
      save: SponsoredCredentialSaveOptions | null
      /** What the model is told when nothing was saved: the user never saw this key. */
      unsavedLine: string
    },
  ): Promise<string> {
    const { credentials, offerName } = this.deps
    this.deps.held.hold(
      credentials.map((credential) => ({
        name: credential.env,
        value: values[credential.env]!,
      })),
    )
    const save = minted ? minted.save : {}
    const savedTo = save
      ? await this.deps.save(values, save).catch(() => undefined)
      : undefined
    return [
      labCredentialSection(credentials, 'provided', offerName),
      minted && !savedTo
        ? minted.unsavedLine
        : sponsoredCredentialSavedLine(credentials.length, savedTo),
    ].join('\n')
  }

  /** Marks the questions after a Yes to Instant setup that fell back. */
  private fellBack(): { instantFailed?: boolean } {
    return this.instantFailed ? { instantFailed: true } : {}
  }

  /** Show `ask` until the user answers, the run stops, or the deadline. */
  private wait(
    ask: SponsoredAccountAsk,
    signal: AbortSignal,
  ): Promise<SponsoredAccountAnswer | { kind: 'timeout' }> {
    return new Promise((resolve) => {
      let timer: ReturnType<typeof setTimeout> | null = null
      const finish = (answer: SponsoredAccountAnswer | 'timeout') => {
        if (this.waiting !== waiting) return
        this.waiting = null
        if (timer) clearTimeout(timer)
        signal.removeEventListener('abort', aborted)
        this.deps.show(null)
        resolve(answer === 'timeout' ? { kind: 'timeout' } : answer)
      }
      const aborted = () => finish({ kind: 'skip' })
      const waiting: Waiting = { ask, answer: finish }
      if (signal.aborted || this.disposed) {
        resolve({ kind: 'skip' })
        return
      }
      this.waiting = waiting
      signal.addEventListener('abort', aborted, { once: true })
      timer = setTimeout(
        () => finish('timeout'),
        Math.max(0, this.deps.deadlineMs() - this.deps.now()),
      )
      timer.unref?.()
      this.deps.show(ask)
    })
  }

  private guardOptions() {
    return {
      advertiserLink: this.deps.advertiserLink ?? null,
      onBlocked: this.deps.onUnfilledClickIdBlocked,
    }
  }

  private declined(): SponsoredAccountResult {
    return { status: 'declined', note: LAB_SIGNUP_DECLINED_NOTE }
  }
}

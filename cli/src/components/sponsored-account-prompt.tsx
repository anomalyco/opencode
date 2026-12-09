import {
  LAB_INSTANT_SETUP_FAILED,
  LAB_INSTANT_SETUP_HEADER,
  LAB_INSTANT_SETUP_NO,
  LAB_INSTANT_SETUP_NO_DESCRIPTION,
  LAB_INSTANT_SETUP_YES,
  LAB_PREFILL_HEADER,
  LAB_PREFILL_NO,
  LAB_PREFILL_NO_DESCRIPTION,
  LAB_PREFILL_YES,
  LAB_PREFILL_YES_DESCRIPTION,
  labInstantSetupQuestion,
  labInstantSetupYesDescription,
  labPrefillQuestion,
} from '@codebuff/common/ads/agentic-ad-lab-run'
import {
  UNFILLED_CLICK_ID_BLOCKED_METRIC,
  isUnfilledClickIdUrl,
} from '@codebuff/common/ads/sponsored-run-links'
import {
  decodePasteBytes,
  stripAnsiSequences,
  TextAttributes,
} from '@opentui/core'
import { useAppContext, useKeyboard } from '@opentui/react'
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react'

import { TerminalLink } from './terminal-link'
import { useTheme } from '../hooks/use-theme'
import { logger } from '../utils/logger'
import { safeOpen } from '../utils/open-url'
import {
  SPONSORED_SIGNUP_NO,
  SPONSORED_SIGNUP_YES,
} from '../utils/sponsored-account-step'
import { isPlainEnterKey } from '../utils/terminal-enter-detection'
import { BORDER_CHARS } from '../utils/ui-constants'

import type {
  SponsoredAccountAnswer,
  SponsoredAccountAsk,
} from '../utils/sponsored-account-step'
import type { KeyEvent, PasteEvent } from '@opentui/core'

/** What the masked field shows instead of the key. */
export function maskedSponsoredKey(value: string): string {
  return value.length === 0 ? '' : '•'.repeat(Math.min(value.length, 32))
}

/**
 * The last guard before a sponsored link is drawn or opened (COD-965): one
 * that still has an unfilled click id is neither. The account step already
 * resolved and guarded it; this only catches a path that did not.
 */
export function shownSponsoredLink(url: string | undefined): string | null {
  if (!url) return null
  if (!isUnfilledClickIdUrl(url)) return url
  logger.warn(
    {
      metric: UNFILLED_CLICK_ID_BLOCKED_METRIC,
      surface: 'cli',
      fallback: 'none',
    },
    '[sponsored-account] blocked a link with an unfilled click id',
  )
  return null
}

function preventDefault(key: KeyEvent): void {
  if ('preventDefault' in key && typeof key.preventDefault === 'function')
    key.preventDefault()
}

/** A printable key press, or null (control keys, modifiers). */
function typed(key: KeyEvent): string | null {
  if (!key.sequence || key.ctrl || key.meta || key.option) return null
  return /^[\x21-\x7e]+$/.test(key.sequence) ? key.sequence : null
}

type Choice = { label: string; description?: string }

/**
 * The two answers of a question the user picks from, Yes first: the sign-in
 * question, and Desktop's Instant setup and `{email}` questions (COD-830),
 * in Desktop's words. Empty for the key form.
 */
function sponsoredAccountChoices(ask: SponsoredAccountAsk): Choice[] {
  if (ask.kind === 'signin')
    return [{ label: SPONSORED_SIGNUP_YES }, { label: SPONSORED_SIGNUP_NO }]
  if (ask.kind === 'instant_setup')
    return [
      {
        label: LAB_INSTANT_SETUP_YES,
        description: labInstantSetupYesDescription(ask.email),
      },
      {
        label: LAB_INSTANT_SETUP_NO,
        description: LAB_INSTANT_SETUP_NO_DESCRIPTION,
      },
    ]
  if (ask.kind === 'prefill')
    return [
      { label: LAB_PREFILL_YES, description: LAB_PREFILL_YES_DESCRIPTION },
      { label: LAB_PREFILL_NO, description: LAB_PREFILL_NO_DESCRIPTION },
    ]
  return []
}

/** The answer a pick means: Yes is the first choice. Null for the key form. */
function choiceAnswer(
  ask: SponsoredAccountAsk,
  yes: boolean,
): SponsoredAccountAnswer | null {
  if (ask.kind === 'signin') return { kind: 'signin', confirmed: yes }
  if (ask.kind === 'instant_setup') return { kind: 'instant_setup', yes }
  if (ask.kind === 'prefill') return { kind: 'prefill', yes }
  return null
}

/**
 * How long a question that would share the email ignores every key but Esc
 * and Ctrl-C after it appears: it can replace the composer mid-keystroke,
 * and Tab, the arrows and Enter are the composer's keys too.
 */
const EMAIL_QUESTION_ARM_MS = 1_000

/** The two questions whose Yes shares the developer's email with the advertiser. */
function sharesEmail(kind: SponsoredAccountAsk['kind']): boolean {
  return kind === 'instant_setup' || kind === 'prefill'
}

/**
 * Where the cursor starts. The questions that would share the email start on
 * No, so only a deliberate Yes shares it (a lone Enter never does); every
 * other question starts on its first choice.
 */
function firstChoice(kind: SponsoredAccountAsk['kind']): number {
  return sharesEmail(kind) ? 1 : 0
}

/**
 * The account step a sponsored run is waiting on, in the composer's place
 * (`sponsored-account-step.ts`): Instant setup's question, the `{email}`
 * question, the sign-in question, or the masked key form.
 *
 * Esc skips the step, except on the two questions that would share the email,
 * where it is a No: the Instant setup question goes on to the ordinary sign-up
 * step, and the `{email}` question opens the page without the email, as
 * dismissing it is on Desktop. An Esc never shares the email or the assertion.
 *
 * The key is typed or pasted into this component's own state and goes
 * straight to the run's in-memory hold: never into the chat input, its
 * history, the transcript or the model's context. It is drawn as dots.
 */
export const SponsoredAccountPrompt: React.FC<{
  ask: SponsoredAccountAsk
  onAnswer: (answer: SponsoredAccountAnswer) => string | null
  /** Ctrl-C: stop the sponsored run, as it does everywhere else in chat. */
  onInterrupt?: () => void
  /** Opens a link the user clicks; injected by tests. */
  openUrl?: (url: string) => void
  /** {@link EMAIL_QUESTION_ARM_MS}; tests shorten it. */
  armMs?: number
}> = ({
  ask,
  onAnswer,
  onInterrupt,
  openUrl = safeOpen,
  armMs = EMAIL_QUESTION_ARM_MS,
}) => {
  const theme = useTheme()
  const { keyHandler } = useAppContext()
  // The caller remounts the prompt for each question (`key={ask.kind}`).
  const shownAt = useRef(Date.now())
  const [choice, setChoice] = useState(() => firstChoice(ask.kind))
  // Keys can arrive in one batch, before a render: Enter reads the latest
  // move here, and takes a Yes only when Yes is also what is drawn.
  const latestChoice = useRef(choice)
  const pick = useCallback((next: number) => {
    latestChoice.current = next
    setChoice(next)
  }, [])
  const [field, setField] = useState(0)
  const [values, setValues] = useState<string[]>([])
  const fields = ask.kind === 'credentials' ? ask.credentials : []
  const choices = sponsoredAccountChoices(ask)

  const edit = useCallback(
    (change: (value: string) => string) => {
      setValues((current) => {
        const next = [...current]
        next[field] = change(current[field] ?? '').slice(0, 4096)
        return next
      })
    },
    [field],
  )

  const submit = useCallback(() => {
    const picked = choiceAnswer(ask, choice === 0 && latestChoice.current === 0)
    if (picked) {
      onAnswer(picked)
      return
    }
    if (field < fields.length - 1 && (values[field] ?? '').length > 0) {
      setField(field + 1)
      return
    }
    const answer: Record<string, string> = {}
    fields.forEach((credential, index) => {
      answer[credential.env] = values[index] ?? ''
    })
    onAnswer({ kind: 'credentials', values: answer })
  }, [ask, choice, field, fields, onAnswer, values])

  // Pastes land in the focused key field, never in the chat input.
  const pasteRef = useRef<(text: string) => void>(() => {})
  pasteRef.current = (text) => {
    if (ask.kind !== 'credentials') return
    edit((value) => value + text.trim())
  }
  useEffect(() => {
    if (!keyHandler) return
    const onPaste = (event: PasteEvent) => {
      pasteRef.current(stripAnsiSequences(decodePasteBytes(event.bytes)))
    }
    keyHandler.on('paste', onPaste)
    return () => {
      keyHandler.off('paste', onPaste)
    }
  }, [keyHandler])

  useKeyboard(
    useCallback(
      (key: KeyEvent) => {
        // Ctrl-C keeps its meaning: it stops the sponsored run. Esc skips
        // only this step, and the run carries on without the account. On the
        // two questions that would share the email it is a No instead: the
        // Instant setup question falls back to the ordinary sign-up step, and
        // the `{email}` question opens the page without the email.
        if (key.ctrl && key.name === 'c') {
          preventDefault(key)
          onAnswer({ kind: 'skip' })
          onInterrupt?.()
          return
        }
        if (key.name === 'escape') {
          preventDefault(key)
          onAnswer(
            ask.kind === 'prefill'
              ? { kind: 'prefill', yes: false }
              : ask.kind === 'instant_setup'
                ? { kind: 'instant_setup', yes: false }
                : { kind: 'skip' },
          )
          return
        }
        if (
          sharesEmail(ask.kind) &&
          Date.now() - shownAt.current < armMs
        ) {
          preventDefault(key)
          return
        }
        if (isPlainEnterKey(key)) {
          preventDefault(key)
          submit()
          return
        }
        if (ask.kind !== 'credentials') {
          if (
            key.name === 'up' ||
            key.name === 'down' ||
            // Tab completes a command in the composer, so it never picks Yes.
            (key.name === 'tab' && !sharesEmail(ask.kind))
          ) {
            preventDefault(key)
            pick(latestChoice.current === 0 ? 1 : 0)
          } else if (
            // The prompt can replace the composer while the user is typing,
            // so on the questions that share the email no letter answers or
            // moves the cursor: typing "try it" then Enter stays a No.
            !sharesEmail(ask.kind) &&
            (key.name === 'y' || key.name === 'n') &&
            !key.ctrl &&
            !key.meta &&
            !key.option
          ) {
            preventDefault(key)
            const picked = choiceAnswer(ask, key.name === 'y')
            if (picked) onAnswer(picked)
          }
          return
        }
        if (key.name === 'backspace') {
          preventDefault(key)
          edit((value) => value.slice(0, -1))
          return
        }
        if (key.name === 'tab' || key.name === 'up' || key.name === 'down') {
          preventDefault(key)
          if (fields.length > 1)
            setField((current) =>
              key.name === 'up' || key.shift
                ? Math.max(0, current - 1)
                : Math.min(fields.length - 1, current + 1),
            )
          return
        }
        const text = typed(key)
        if (text !== null) {
          preventDefault(key)
          edit((value) => value + text)
        }
      },
      [armMs, ask, edit, fields.length, onAnswer, onInterrupt, pick, submit],
    ),
  )

  // Once per question, not per keystroke: the guard logs what it blocks.
  const signinUrl = useMemo(
    () => (ask.kind === 'signin' ? shownSponsoredLink(ask.url) : null),
    [ask],
  )
  const shownLinks = useMemo(
    () => fields.map((credential) => shownSponsoredLink(credential.getUrl)),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [ask],
  )

  const title =
    ask.kind === 'instant_setup'
      ? ` ${LAB_INSTANT_SETUP_HEADER} `
      : ask.kind === 'prefill'
        ? ` ${LAB_PREFILL_HEADER} `
        : ask.kind === 'signin'
          ? ' Sign in to continue '
          : ` Connect ${ask.offerName} `

  // The answers, Yes first; the chosen one's description under it, as the
  // ask_user options show theirs.
  const choiceLines = choices.map(({ label, description }, index) => (
    <box key={label} style={{ flexDirection: 'column' }}>
      <text
        style={{ fg: index === choice ? theme.primary : theme.muted }}
        attributes={index === choice ? TextAttributes.BOLD : undefined}
      >
        {`${index === choice ? '›' : ' '} ${label}`}
      </text>
      {index === choice && description ? (
        <text style={{ fg: theme.muted, marginLeft: 4, wrapMode: 'word' }}>
          {description}
        </text>
      ) : null}
    </box>
  ))
  // A Yes to Instant setup that fell back, said on the step that follows.
  const fallback =
    ask.kind !== 'instant_setup' && ask.instantFailed ? (
      <text style={{ fg: theme.error, wrapMode: 'word' }}>
        {LAB_INSTANT_SETUP_FAILED}
      </text>
    ) : null

  return (
    <box
      title={title}
      titleAlignment="center"
      style={{
        width: '100%',
        flexDirection: 'column',
        borderStyle: 'single',
        borderColor: theme.primary,
        customBorderChars: BORDER_CHARS,
        paddingLeft: 1,
        paddingRight: 1,
      }}
    >
      {ask.kind === 'instant_setup' || ask.kind === 'prefill' ? (
        <>
          {fallback}
          <text style={{ fg: theme.foreground, wrapMode: 'word' }}>
            {ask.kind === 'instant_setup'
              ? labInstantSetupQuestion(ask.offerName, ask.email)
              : labPrefillQuestion(ask.offerName, ask.email)}
          </text>
          {choiceLines}
          <text style={{ fg: theme.muted }}>
            ↑↓ choose · Enter confirm · Esc no
          </text>
        </>
      ) : ask.kind === 'signin' ? (
        <>
          {fallback}
          <text style={{ fg: theme.foreground, wrapMode: 'word' }}>
            {ask.opened
              ? `Create a free account, or sign in, in the browser tab I just opened. That’s the last thing I need to finish setting it up.`
              : `Create a free account, or sign in, at this link. That’s the last thing I need to finish setting it up:`}
          </text>
          {signinUrl ? (
            <TerminalLink
              text={signinUrl}
              lineWrap
              onActivate={() => openUrl(signinUrl)}
            />
          ) : null}
          {choiceLines}
          <text style={{ fg: theme.muted }}>
            ↑↓ choose · Enter confirm · Esc no
          </text>
        </>
      ) : (
        <>
          {fallback}
          <text style={{ fg: theme.foreground, wrapMode: 'word' }}>
            {`The sponsored task needs your ${ask.offerName} key. It is used for this task's commands, saved to your project's git-ignored env file, and never shown to the agent.`}
          </text>
          {fields.map((credential, index) => (
            <box key={credential.env} style={{ flexDirection: 'column' }}>
              <text
                style={{ fg: index === field ? theme.primary : theme.muted }}
                attributes={index === field ? TextAttributes.BOLD : undefined}
              >
                {`${credential.label} (${credential.env})`}
              </text>
              {shownLinks[index] ? (
                <TerminalLink
                  text={shownLinks[index]!}
                  lineWrap
                  onActivate={() => openUrl(shownLinks[index]!)}
                />
              ) : null}
              <text style={{ fg: theme.foreground }}>
                {`${index === field ? '›' : ' '} ${maskedSponsoredKey(values[index] ?? '')}${index === field ? '▏' : ''}`}
              </text>
            </box>
          ))}
          {ask.error ? (
            <text style={{ fg: theme.error, wrapMode: 'word' }}>
              {ask.error}
            </text>
          ) : null}
          <text style={{ fg: theme.muted }}>
            Paste or type the key · Enter connect · Esc skip
          </text>
        </>
      )}
    </box>
  )
}

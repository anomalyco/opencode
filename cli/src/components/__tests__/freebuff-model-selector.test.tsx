import { getFreebucksInfo } from '@codebuff/common/types/freebuff-session'
import { SOLAR_PRICE_CHANGES } from '@codebuff/common/constants/freebuff-solar-promo'
import {
  toLandingSession,
  resolveFreebuffModelPickForSession,
} from '../../hooks/use-freebuff-session'
import { freebucksFixture } from '@codebuff/common/testing/freebuff'
import { FREEBUCKS_SHARED_DEVICE_NOTE } from '@codebuff/common/util/freebuff-hours'
import { FREEBUFF_EARN_PROMPT_SHORT } from '@codebuff/common/constants/freebuff-earn'
import { afterEach, beforeAll, describe, expect, test, spyOn } from 'bun:test'
import { createTestRenderer } from '@opentui/core/testing'
import { createRoot, flushSync } from '@opentui/react'
import React from 'react'

import * as openUrl from '../../utils/open-url'
import { FreebuffModelSelector } from '../freebuff-model-selector'
import {
  DEFAULT_FREEBUFF_MODEL_ID,
  FALLBACK_FREEBUFF_MODEL_ID,
  FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID,
  FREEBUFF_MIMO_V25_MODEL_ID,
  FREEBUFF_GLM_V53_FLASH_MODEL_ID,
  FREEBUFF_SOLAR_MINI_4_MODEL_ID,
  FREEBUFF_FABLE_5_1_MODEL_ID,
  FREEBUFF_GEMINI_38_FLASH_MODEL_ID,
  FREEBUFF_GLM_V52_MODEL_ID,
  FREEBUFF_GPT_6_LUNA_MODEL_ID,
  FREEBUFF_MINIMAX_M3_MODEL_ID,
  FREEBUFF_MODELS,
  getFreebuffModelSupersededBy,
  isFreebuffModelId,
  FREEBUFF_LIMITED_TIER_PLAN_ONLY_MODEL_IDS,
  FREEBUFF_LIMITED_TIER_WITHDRAWN_MODEL_IDS,
  isFreebuffLimitedTierWithdrawnModelId,
  getFreebuffModel,
  LIMITED_FREEBUFF_HERO_MODEL_ID,
  LIMITED_FREEBUFF_MODELS,
  FREEBUFF_ENABLE_FAST_MODE_IN_UI,
} from '@codebuff/common/constants/freebuff-models'

import { initializeThemeStore } from '../../hooks/use-theme'
import {
  getSelectedFreebuffModel,
  useFreebuffModelStore,
} from '../../state/freebuff-model-store'
import { useFreebuffSessionStore } from '../../state/freebuff-session-store'

let cleanupRenderer: (() => void) | undefined

/**
 * The instant every render in this file happens at.
 *
 * Row availability is time-of-day dependent, so reading the real clock made
 * these assertions depend on the hour CI ran at: V4 Pro is `off_peak_only` and
 * closes for DeepSeek's expensive window (00:00-10:00 UTC), and a closed row
 * draws no supersession notice and is not joinable — which is how the
 * switch-to-Flash test went red on an unrelated PR (#1927) and green on one
 * merged the same day (#1924).
 *
 * 19:00 UTC on a fixed date is outside that window AND inside deployment hours
 * (15:00 Eastern, 12:00 Pacific), so every catalog row is open here regardless
 * of which of the two availability rules it carries. The relative fixtures
 * below are built from this same instant rather than the real clock, or a
 * countdown measured against the frozen picker would run backwards.
 */
const FIXED_NOW_MS = Date.UTC(2026, 7, 20, 19, 0, 0)

beforeAll(() => {
  initializeThemeStore()
})

afterEach(() => {
  cleanupRenderer?.()
  cleanupRenderer = undefined
  useFreebuffSessionStore.getState().setSession(null)
  useFreebuffSessionStore.getState().setFailure(null)
  useFreebuffModelStore.getState().setSelectedModel(FALLBACK_FREEBUFF_MODEL_ID)
})

const renderSelector = async (
  maxHeight = 40,
  startSession?: (model: string) => Promise<void>,
  width = 100,
  nowMs = FIXED_NOW_MS,
  onSelectModel?: (model: string) => void,
  initialView: 'model' | 'reasoning' = 'model',
) => {
  // Tear down any selector this test already rendered. Only the LAST one was
  // reachable from afterEach, so a test that renders twice used to leave the
  // earlier root mounted — and a mounted selector keeps running its landing
  // repair effect, rewriting the shared model store out from under whichever
  // test ran next.
  cleanupRenderer?.()
  cleanupRenderer = undefined
  const setup = await createTestRenderer({ width, height: Math.max(40, maxHeight), kittyKeyboard: true })
  const root = createRoot(setup.renderer)
  cleanupRenderer = () => {
    flushSync(() => root.unmount())
    setup.renderer.destroy()
  }
  flushSync(() =>
    root.render(
      <FreebuffModelSelector
        maxHeight={maxHeight}
        nowMs={nowMs}
        startSession={startSession}
        onSelectModel={onSelectModel}
        initialView={initialView}
      />,
    ),
  )
  await setup.renderOnce()
  return setup
}

test.each([
  ['2026-09-17T23:00:00Z', '2026-09-19T06:00:00Z', 10, 15],
  ['2026-09-17T21:00:00Z', '2026-09-18T22:00:00Z', 15, 10],
] as const)('the mounted CLI picker catches up after multi-day sleep from %s', async (issued, resumed, before, after) => {
  const now = Date.parse(issued)
  const clock = spyOn(Date, 'now').mockReturnValue(now)
  const realTimeout = globalThis.setTimeout
  let wake: (() => void) | undefined
  const timer = spyOn(globalThis, 'setTimeout').mockImplementation(((fn: () => void, ms: number, ...args: unknown[]) => {
    if (ms >= 3_600_000) wake = fn
    return realTimeout(fn, ms, ...args)
  }) as typeof setTimeout)
  const id = FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID
  try {
    useFreebuffSessionStore.getState().setSession({
      status: 'none', accessTier: 'full',
      freebucks: {
        ...freebucksFixture(25, { [id]: before }),
        offPeak: { [id]: { startHourUtc: 22, endHourUtc: 6, price: 10, regularPrice: 15 } },
        priceChanges: [],
        priceNotices: { [id]: 'Server fallback price notice' },
      },
    })
    useFreebuffModelStore.getState().setSelectedModel(id)
    const setup = await renderSelector(40, undefined, 100, now)
    expect(setup.captureCharFrame()).toMatch(new RegExp(`│ +${before / 5}x`))
    // At peak, line 2 says when the off-peak price is back.
    expect(setup.captureCharFrame().includes('2x from')).toBe(before === 15)
    expect(setup.captureCharFrame()).not.toContain('Off-peak')
    expect(setup.captureCharFrame()).not.toContain('normally 15/hr')
    expect(setup.captureCharFrame()).not.toContain('Server fallback price notice')
    expect(wake).toBeDefined()
    flushSync(() => {
      clock.mockReturnValue(Date.parse(resumed))
      wake!()
    })
    await setup.renderOnce()
    expect(setup.captureCharFrame()).toMatch(new RegExp(`│ +${after / 5}x`))
    expect(setup.captureCharFrame().includes('2x from')).toBe(after === 15)
    expect(setup.captureCharFrame()).not.toContain('Off-peak')
    expect(setup.captureCharFrame()).not.toContain('normally 15/hr')
  } finally {
    cleanupRenderer?.()
    cleanupRenderer = undefined
    timer.mockRestore()
    clock.mockRestore()
  }
})

test.each([
  ['priceNotices', 40],
  ['priceNotices', 100],
  ['peak', 40],
  ['peak', 100],
] as const)('legacy %s copy stays hidden at %s columns while Flash remains selectable', async (payload, width) => {
  const id = FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID
  const price = payload === 'peak' ? 25 : 10
  useFreebuffSessionStore.getState().setSession({
    status: 'none',
    accessTier: 'full',
    freebucks: {
      ...freebucksFixture(25, { [id]: price }),
      priceNotices: { [id]: 'Off-peak pricing · 15 Freebucks/hour at peak' },
      ...(payload === 'peak' ? {
        peak: {
          modelIds: [id],
          surcharge: 10,
          endsAt: new Date(FIXED_NOW_MS + 3_600_000).toISOString(),
        },
      } : {}),
    },
  })
  useFreebuffModelStore.getState().setSelectedModel(id)
  const requested: string[] = []
  const setup = await renderSelector(40, async (model) => { requested.push(model) }, width)
  const frame = setup.captureCharFrame()
  expect(frame).toContain('› DeepSeek V4.1 Flash')
  expect(frame).toContain('Smart &')
  expect(frame).toMatch(new RegExp(`│ +${price / 5}x`))
  expect(frame).not.toMatch(/Off-peak|Peak pricing|charges double|Freebucks\/hour at peak/)
  flushSync(() => setup.mockInput.pressEnter())
  await setup.renderOnce()
  expect(requested).toEqual([id])
})

test('a row reads its price as a multiplier, 1x included; a free row carries none', async () => {
  useFreebuffSessionStore.getState().setSession({
    status: 'none',
    accessTier: 'full',
    freebucks: {
      ...freebucksFixture(25, {
        [FREEBUFF_GLM_V53_FLASH_MODEL_ID]: 0,
        [FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID]: 5,
        [FREEBUFF_MIMO_V25_MODEL_ID]: 15,
      }),
      planRequiredModelIds: [],
    },
  })
  // A non-hero pick, so the picker opens expanded.
  useFreebuffModelStore.getState().setSelectedModel(FREEBUFF_GLM_V53_FLASH_MODEL_ID)
  const frame = (await renderSelector(60)).captureCharFrame()
  const lines = frame.split('\n')
  const detailsOf = (name: string) =>
    lines[lines.findIndex((line) => line.includes(name)) + 1] ?? ''
  expect(detailsOf(getFreebuffModel(FREEBUFF_MIMO_V25_MODEL_ID).displayName)).toContain('3x')
  expect(detailsOf('GLM 5.3 Flash')).not.toMatch(/\dx\b/)
  expect(detailsOf('DeepSeek V4.1 Flash')).toContain('1x')
  expect(frame).not.toContain('0x')
  expect(frame).not.toContain('Freebucks')
  expect(frame).toContain('FREE · 5:00/5:00 hours daily')
})

test('a solo-session discount shows the price the row charges, Free when it covers it', async () => {
  useFreebuffSessionStore.getState().setSession({
    status: 'none',
    accessTier: 'full',
    freebucks: {
      ...freebucksFixture(25, {
        [FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID]: 15,
        [FREEBUFF_MIMO_V25_MODEL_ID]: 30,
      }),
      planRequiredModelIds: [],
      soloDiscount: 15,
    },
  })
  useFreebuffModelStore.getState().setSelectedModel(FREEBUFF_GLM_V53_FLASH_MODEL_ID)
  const frame = (await renderSelector(60)).captureCharFrame()
  const lines = frame.split('\n')
  const detailsOf = (name: string) =>
    lines[lines.findIndex((line) => line.includes(name)) + 1] ?? ''
  expect(detailsOf(getFreebuffModel(FREEBUFF_MIMO_V25_MODEL_ID).displayName)).toContain('3x')
  expect(detailsOf(getFreebuffModel(FREEBUFF_MIMO_V25_MODEL_ID).displayName)).not.toContain('6x')
  expect(detailsOf('DeepSeek V4.1 Flash')).toContain('Free')
  expect(detailsOf('DeepSeek V4.1 Flash')).not.toContain('3x')
})

/**
 * LIMITED tier, which since 2026-08-31 is the only tier where the reward is a
 * MODEL you can select. At full access the reward is an extra premium session
 * and the reward model is an ordinary unmetered grid row, so there is no
 * earned selection there for the landing repair to keep or discard.
 */
/** No pool header ("PREMIUM" over the premium pool's rows): the only line
 *  naming Premium is its section header (2026-11-02). */
const expectNoPoolHeader = (frame: string) =>
  expect(
    frame
      .split('\n')
      .filter((line) => line.includes('PREMIUM'))
      .filter((line) => !line.startsWith('PREMIUM · Strongest')),
  ).toEqual([])

test('the Freebucks picker waits after an expired reset and displays a confirmed refill', async () => {
  const meter = freebucksFixture(0)
  const publish = (remaining: number, resetAt: number) => {
    flushSync(() => useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      freebucks: {
        ...meter,
        balance: remaining,
        daily: { ...meter.daily, limit: 100, remaining, spent: 100 - remaining, resetAt: new Date(resetAt).toISOString() },
      },
    }))
  }
  publish(0, FIXED_NOW_MS + 60_000)
  const setup = await renderSelector(48)
  expect(setup.captureCharFrame()).toContain('0:00/20:00 hours daily · resets in 1m')
  for (const resetAt of [FIXED_NOW_MS, FIXED_NOW_MS - 60_000]) {
    publish(0, resetAt)
    await setup.renderOnce()
    expect(setup.captureCharFrame()).toContain('0:00/20:00 hours daily · Updating balance…')
    expect(setup.captureCharFrame()).not.toContain('resets in now')
  }
  publish(100, FIXED_NOW_MS + 86_400_000)
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain('20:00/20:00 hours daily · resets in 1d 0h')
  expect(setup.captureCharFrame()).not.toContain('Updating balance')
})

describe('FreebuffModelSelector referral banner', () => {
  // Rewards are hours now, never a model to unlock. A limited referral block
  // from an older server may still carry a reward balance; it must not bring
  // back the "<model> unlocked" card or its launch action.
  test('draws no reward-model card for a limited balance', async () => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'limited',
      referral: {
        code: 'test-referral',
        referrerName: null,
        qualifiedCount: 1,
        weeklySessionsRemaining: 1,
        resetAt: new Date(FIXED_NOW_MS + 60_000).toISOString(),
        githubLinked: true,
      },
    })
    const frame = (await renderSelector(48)).captureCharFrame()
    expect(frame).toContain('Copy invite link')
    expect(frame).not.toContain('unlocked')
    expect(frame).not.toContain('▶ ')
  })
})

describe('FreebuffModelSelector tier layout', () => {
  test('keeps the referral actions on one condensed row', async () => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      referral: {
        code: 'test-referral',
        referrerName: null,
        qualifiedCount: 0,
        weeklySessionsRemaining: 0,
        resetAt: new Date(FIXED_NOW_MS + 60_000).toISOString(),
        githubLinked: true,
      },
    })
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_MINIMAX_M3_MODEL_ID)

    // 48 rows since 2026-09-23: Solar Mini 4 and Space Bunny Alpha made the
    // full catalog one row taller than a 40-row frame holds with the referral
    // actions beneath it.
    // 52 rows: GPT-6.1 Sol (2026-09-29) made the catalog one row taller again.
    // 53 rows once FREEBUFF_ENABLE_FAST_MODE_IN_UI lists DeepSeek V4.1 Flash Fast.
    // Five more for the three section headers and the gaps between them, and
    // four for GPT-6.1 Terra's card (2026-10-26).
    const frame = (await renderSelector(FREEBUFF_ENABLE_FAST_MODE_IN_UI ? 62 : 61)).captureCharFrame()
    const actionRow =
      frame.split('\n').find((line) => line.includes('Copy invite link')) ?? ''

    // The label is shared with Desktop and the browser
    // (FREEBUFF_EARN_PROMPT_SHORT), so asserting the constant rather than the
    // string keeps the three surfaces free to be re-worded together — which is
    // the whole reason it is shared. What this test is really pinning is that
    // it sits on the SAME row as the copy control.
    expect(actionRow).toContain(FREEBUFF_EARN_PROMPT_SHORT)
    expect(frame).not.toContain('Or earn')
    expect(frame).not.toContain('for small tasks')
  })

  test('focuses the saved pick, not the hero', async () => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
    })
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_SOLAR_MINI_4_MODEL_ID)

    const setup = await renderSelector()
    // Standard (Unlimited until 2026-11-02) is last since 2026-10-14, so the saved pick sits below the
    // fold: the frame after the first measurement scrolls it into view.
    await new Promise((resolve) => setTimeout(resolve, 0))
    await setup.renderOnce()
    const frame = setup.captureCharFrame()
    expect(frame).toContain('› Solar Mini 4.5')
    expect(frame).not.toContain('› MiMo v2.6 Flash Fast')
  })

  /**
   * ARMED, NOT DELETED. The catalog carries NO supersedes notice as of
   * 2026-08-21: V4 Pro held the last one ("V4 Flash is what we recommend") and
   * it was removed when Pro moved to a flat-priced lane and Flash became the
   * row that sleeps at peak — pointing Pro at Flash now steers users to a model
   * that is closed for ten hours precisely when Pro is their best option.
   *
   * The RULE this guards — only the selected row nags, so the list does not
   * repeat one notice on every row it applies to — is UI logic that outlives
   * any particular pair of models, so it runs again automatically the next time
   * a supersedes notice exists rather than being re-derived from a regression.
   */
  const allModelIds = FREEBUFF_MODELS.map((m) => m.id)
  const supersededModelId = allModelIds.find((id) =>
    getFreebuffModelSupersededBy(id, allModelIds),
  )
  test.if(Boolean(supersededModelId))(
    'shows the supersedes nudge only on the row the user is on',
    async () => {
      useFreebuffSessionStore.getState().setSession({
        status: 'none',
        accessTier: 'full',
      })
      // Assert against the real copy rather than a hardcoded fragment, so
      // rewording the notice doesn't fail this test for the wrong reason. It
      // must still render on ONE line — the width math reserves its length.
      const superseded = getFreebuffModelSupersededBy(
        supersededModelId!,
        allModelIds,
      )!
      const notice = superseded.notice
      const occurrences = (frame: string) => frame.split(notice).length - 1

      // On a superseded model: the nudge appears, once, on that model's card.
      useFreebuffModelStore.getState().setSelectedModel(supersededModelId!)
      const onSuperseded = (await renderSelector()).captureCharFrame()
      expect(occurrences(onSuperseded)).toBe(1)

      // On a row that is NOT superseded, that notice stays quiet — otherwise
      // the list would repeat it on every row it applies to.
      const otherId = allModelIds.find((id) => id !== supersededModelId)!
      useFreebuffModelStore.getState().setSelectedModel(otherId)
      const onOther = (await renderSelector()).captureCharFrame()
      expect(occurrences(onOther)).toBe(0)

      // And on the replacement itself: no nudge at all.
      useFreebuffModelStore.getState().setSelectedModel(superseded.modelId)
      const onCurrent = (await renderSelector()).captureCharFrame()
      expect(occurrences(onCurrent)).toBe(0)
    },
  )

  test('draws no NEW pill on a compiled row: only Claude Haiku 5.5 is New', async () => {
    // Product, 2026-10-13: the one New pill is the catalog's, on the two
    // Claude Haiku 5.5 rows; no compiled row carries `newBadge`.
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
    })
    // Selected explicitly: `isNew` sits on the V4 Flash row, and the collapsed
    // view draws only the card the user is on — which is V4 Pro by default
    // since 2026-08-21, and carries no badge.
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID)
    const frame = (await renderSelector()).captureCharFrame()
    expect(frame).toContain('DeepSeek V4.1 Flash')
    expect(frame).not.toContain('NEW')
  })

  test('places the exhausted-quota recommendation beneath its section', async () => {
    const resetAt = new Date(FIXED_NOW_MS + 60_000).toISOString()
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      rateLimitsByModel: {
        [FREEBUFF_GPT_6_LUNA_MODEL_ID]: {
          model: FREEBUFF_GPT_6_LUNA_MODEL_ID,
          limit: 6,
          period: 'pacific_day',
          resetTimeZone: 'America/Los_Angeles',
          resetAt,
          windowHours: 24,
          recentCount: 6,
        },
      },
    })
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_MINIMAX_M3_MODEL_ID)

    const setup = await renderSelector()
    const frame = setup.captureCharFrame()
    const sectionHeaderIndex = frame.indexOf('PREMIUM · Strongest')
    // Located by the ROW rather than by a ' RECOMMENDED ' border title, which
    // was removed on 2026-08-21 — nothing in the picker is badged as a
    // recommendation any more. The property under test is unchanged: when the
    // premium pool is spent, the row the user is steered onto sits in its
    // section (Premium, the first since 2026-10-14) rather than above the list.
    //
    // MiMo 2.5 is that row since 2026-08-18 — Flash moved into the premium
    // group and can no longer be what a spent user lands on.
    const heroModelIndex = frame.indexOf('MiMo v2.6 Flash Fast', sectionHeaderIndex)

    expect(sectionHeaderIndex).toBeGreaterThanOrEqual(0)
    expect(heroModelIndex).toBeGreaterThan(sectionHeaderIndex)
  })

  test('collapses to the unlimited hero when the premium default is spent', async () => {
    // A returning user sitting on a spent PREMIUM row opens the picker already
    // on a row `pick` silently refuses. Both the selection AND the cursor have
    // to leave it, or Enter does nothing with no explanation — and the picker
    // has to collapse onto the replacement, or it opens on greyed, unusable
    // premium rows with the recommendation below them.
    //
    // KEYED ON A PREMIUM ROW (Luna), NOT ON THE DEFAULT. It used to key on
    // DEFAULT_FREEBUFF_MODEL_ID, which was right for as long as every default
    // was premium — 2026-08-12 to 08-30. The default is now unmetered, so
    // exhausting "its pool" exhausts nothing and the step-down under test never
    // fires. Keying on the row that actually HAS a pool keeps this covering the
    // behaviour rather than passing vacuously.
    const resetAt = new Date(FIXED_NOW_MS + 60_000).toISOString()
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      rateLimitsByModel: {
        [FREEBUFF_GPT_6_LUNA_MODEL_ID]: {
          model: FREEBUFF_GPT_6_LUNA_MODEL_ID,
          limit: 6,
          period: 'pacific_day',
          resetTimeZone: 'America/Los_Angeles',
          resetAt,
          windowHours: 24,
          recentCount: 6,
        },
      },
    })
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_GPT_6_LUNA_MODEL_ID)

    const setup = await renderSelector()
    await Promise.resolve()
    await setup.renderOnce()
    await setup.renderOnce()

    // Lands on the RECOMMENDATION, which is now unmetered — so unlike every
    // version of this test since 2026-08-12 the destination is not the
    // fallback. The user is moved off the row they cannot use and onto the one
    // the picker leads with, rather than being demoted two steps.
    expect(getSelectedFreebuffModel()).toBe(DEFAULT_FREEBUFF_MODEL_ID)
    const frame = setup.captureCharFrame()
    // `›` is the cursor: it has to be on the row Enter now commits.
    expect(frame).toContain(
      `› ${getFreebuffModel(DEFAULT_FREEBUFF_MODEL_ID).displayName}`,
    )
    // …and that row is the whole screen, exactly as for a user who is already
    // on the recommendation. The spent rows live behind the toggle.
    expect(frame).toContain('See all')
    expect(frame).not.toContain('PREMIUM')
  })

  test('repairs an invalid selection to the unlimited recommendation when premium is exhausted', async () => {
    const resetAt = new Date(FIXED_NOW_MS + 60_000).toISOString()
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      rateLimitsByModel: {
        [FREEBUFF_GPT_6_LUNA_MODEL_ID]: {
          model: FREEBUFF_GPT_6_LUNA_MODEL_ID,
          limit: 6,
          period: 'pacific_day',
          resetTimeZone: 'America/Los_Angeles',
          resetAt,
          windowHours: 24,
          recentCount: 6,
        },
      },
    })
    useFreebuffModelStore.getState().setSelectedModel(FREEBUFF_GLM_V52_MODEL_ID)

    const setup = await renderSelector()
    await Promise.resolve()
    await setup.renderOnce()
    await setup.renderOnce()

    // Repaired onto the recommendation. Was the fallback while the default was
    // premium; an unmetered default is always joinable, so an invalid selection
    // now lands on the row the picker leads with.
    expect(getSelectedFreebuffModel()).toBe(DEFAULT_FREEBUFF_MODEL_ID)
    expect(setup.captureCharFrame()).toContain(
      `› ${getFreebuffModel(DEFAULT_FREEBUFF_MODEL_ID).displayName}`,
    )
  })

  test('shows every limited-tier model when the access tier arrives after mount', async () => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
    })
    // The pick must DIFFER from the recommendation, or the picker mounts
    // collapsed and this test asserts nothing about the list. `expanded` is
    // computed once, in a useState initializer, so the state at MOUNT is what
    // decides it — the later tier change cannot reopen it.
    //
    // This was GLM 5.3 Flash until 2026-09-05, when GLM became the default and
    // the pick silently became the recommendation. Any joinable non-default row
    // in both catalogs restores the intent.
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_MIMO_V25_MODEL_ID)
    // Tall enough for the whole limited list, plan rows included (2026-09-30).
    const setup = await renderSelector(80)

    flushSync(() => {
      useFreebuffSessionStore.getState().setSession({
        status: 'none',
        accessTier: 'limited',
      })
    })
    await Promise.resolve()
    await setup.renderOnce()
    await setup.renderOnce()

    const frame = setup.captureCharFrame()
    // From the catalog, not a hardcoded list: the point is that NONE of the
    // tier's rows stay hidden when the tier arrives late.
    for (const model of LIMITED_FREEBUFF_MODELS) {
      expect(frame).toContain(model.displayName)
    }
    // The rows a plan unlocks at limited access are LISTED to a planless
    // account since 2026-09-30, drawn locked exactly like a full-access
    // paid-only row: "Paid plan" on the detail line, no price. No plan-lock
    // list arrived with this session, so the tier's own fallback decides.
    // GPT-6.1 Sol and Terra are not listed at all: no plan opens them there
    // since 2026-11-02.
    const lines = frame.split('\n')
    const planRows = FREEBUFF_MODELS.filter(
      (m) =>
        FREEBUFF_LIMITED_TIER_PLAN_ONLY_MODEL_IDS.includes(m.id) &&
        !isFreebuffLimitedTierWithdrawnModelId(m.id),
    )
    for (const id of FREEBUFF_LIMITED_TIER_WITHDRAWN_MODEL_IDS) {
      const model = FREEBUFF_MODELS.find((m) => m.id === id)!
      expect(
        lines.some((line) => line.includes('│') && line.includes(model.displayName)),
      ).toBe(false)
    }
    expect(planRows.length).toBeGreaterThan(0)
    // The card's own line: a section hint may name a model too.
    const cardLine = (name: string) =>
      lines.findIndex((line) => line.includes('│') && line.includes(name))
    for (const model of planRows) {
      const row = cardLine(model.displayName)
      expect(row).toBeGreaterThanOrEqual(0)
      expect(lines[row + 1] ?? '').toContain('Paid plan')
    }
    // No limited row is locked.
    for (const model of LIMITED_FREEBUFF_MODELS) {
      const row = cardLine(model.displayName)
      expect(lines[row + 1] ?? '').not.toContain('Paid plan')
    }
    // No pool header: the rows sit in Desktop's sections, as at full access.
    expectNoPoolHeader(frame)
    expect(frame).toContain('STANDARD · Free and low-cost models')
  })

  test("on the meter, rows sit in Desktop's sections, Premium's pick marked Recommended", async () => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      freebucks: freebucksFixture(100),
    })
    // A row under More, so the picker opens expanded (GPT-6 Luna until it
    // moved into Powerful's view on 2026-11-06).
    useFreebuffModelStore.getState().setSelectedModel('mimo/mimo-v2.6-pro')
    const frame = (await renderSelector(100)).captureCharFrame()
    const lines = frame.split('\n')
    const cardLine = (name: string) =>
      lines.findIndex((line) => line.includes('│') && line.includes(name))
    // Standard last since 2026-10-14 (Unlimited until 2026-11-02).
    const order = [
      lines.findIndex((line) => line.startsWith('PREMIUM · Strongest')),
      // DeepSeek V4.1 Flash leads Premium as its pick since 2026-10-14.
      cardLine('DeepSeek V4.1 Flash'),
      // MiMo v2.6 Flash Fast waits under More since 2026-10-30.
      cardLine('MiMo v2.6 Flash Fast'),
      lines.findIndex((line) => line.startsWith('POWERFUL · Frontier')),
      // GPT-6 Luna leads Powerful, behind a plan, since 2026-11-06.
      cardLine('GPT-6 Luna'),
      ...(FREEBUFF_ENABLE_FAST_MODE_IN_UI ? [cardLine('DeepSeek V4.1 Flash Fast')] : []),
      lines.findIndex((line) => line.startsWith('STANDARD · Free and low-cost models')),
      cardLine('Solar Pro 4'),
    ]
    expect(order.every((at) => at >= 0)).toBe(true)
    expect(order).toEqual([...order].sort((a, b) => a - b))
    expect(lines[cardLine('DeepSeek V4.1 Flash') + 1]).toContain('Recommended')
    expect(lines[cardLine('MiMo v2.6 Flash Fast') + 1]).not.toContain('Recommended')
    // Flash Fast is not badged Recommended since 2026-10-07.
    if (FREEBUFF_ENABLE_FAST_MODE_IN_UI) {
      expect(lines[cardLine('DeepSeek V4.1 Flash Fast') + 1]).not.toContain('Recommended')
    }
    expect(lines[cardLine('GPT-6 Luna') + 1]).not.toContain('Recommended')
    expect(lines[cardLine('Solar Pro 4') + 1]).not.toContain('Recommended')
    // Withdrawn 2026-10-06.
    expect(cardLine('Space Bunny Alpha')).toBe(-1)
  })

  test('lists the paid-only row to a free account, locked', async () => {
    // Listed rather than hidden since 2026-09-21: Gemini 3.8 Flash says "Paid
    // plan" on its detail line instead of a price, and so does GPT-6 Luna
    // since 2026-11-06. MiMo 2.6 Pro is open to every full-access account
    // since 2026-09-25, so it is not.
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
    })
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_MINIMAX_M3_MODEL_ID)
    const lines = (await renderSelector(100)).captureCharFrame().split('\n')
    const gemini = lines.findIndex((line) => line.includes('Gemini 3.8 Flash'))
    expect(gemini).toBeGreaterThanOrEqual(0)
    expect(lines[gemini + 1]).toContain('Paid plan')
    const luna = lines.findIndex((line) => line.includes('GPT-6 Luna'))
    expect(luna).toBeGreaterThanOrEqual(0)
    expect(lines[luna + 1]).toContain('Paid plan')
    const mimoPro = lines.findIndex((line) => line.includes('MiMo 2.6 Pro'))
    expect(mimoPro).toBeGreaterThanOrEqual(0)
    expect(lines[mimoPro + 1] ?? '').not.toContain('Paid plan')
    expect(lines.some((line) => line.includes('MiMo v2.6 Flash Fast'))).toBe(true)
  })

  test('shows MiMo 2.6 Pro to a paying account, with no price caveat', async () => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      subscription: { tierId: 'starter', tiers: [] },
    })
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_MINIMAX_M3_MODEL_ID)
    const frame = (await renderSelector(100)).captureCharFrame()
    expect(frame).toContain('MiMo 2.6 Pro')
    expect(frame).not.toContain('Price subject to change')
  })

  test('badges only natively multimodal rows with Images', async () => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
    })
    // Expanded (a saved non-recommended pick) so every row is on screen.
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_MINIMAX_M3_MODEL_ID)

    const rowOf = (frame: string, name: string) =>
      frame.split('\n').find((line) => line.includes(name)) ?? ''
    const frame = (await renderSelector()).captureCharFrame()

    // Natively multimodal: the badge is a real capability claim.
    expect(rowOf(frame, 'MiMo v2.6 Flash Fast')).toContain('Images')
    expect(rowOf(frame, 'GPT-6 Luna')).toContain('Images')
    expect(rowOf(frame, 'MiMo v2.6 Flash Fast')).toContain('Images')
    // Text-only. They still accept a pasted image (read server-side as a
    // description), but badging them made the label mean nothing — and the
    // badge is what widened the hero card.
    expect(rowOf(frame, 'DeepSeek V4 Flash')).not.toContain('Images')
    expect(rowOf(frame, 'DeepSeek V4 Pro')).not.toContain('Images')
  })

  test('says the reasoning effort on rows whose catalog entry carries one', async () => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
    })
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_MINIMAX_M3_MODEL_ID)

    // Anchored on taglines: model names also appear in superseded-notice lines
    const rowOf = (frame: string, tagline: string) =>
      frame.split('\n').find((line) => line.includes(tagline)) ?? ''
    const frame = (await renderSelector()).captureCharFrame()

    expect(rowOf(frame, 'Smart & Fast')).toContain('• High')
    const lunaRow = rowOf(frame, 'GPT-6 Luna')
    expect(lunaRow).toContain('Strong all-around')
    expect(lunaRow).toContain('• High')
    expect(rowOf(frame, 'MiniMax M3')).not.toContain('Reasoning')
  })

  test('off the meter, the rows still sit in the sections, with no pool counts', async () => {
    // No Freebucks block: a quota-exempt account, or a local server whose
    // FREEBUFF_FREEBUCKS_AUDIENCE leaves this account off the meter.
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
    })
    // Not the hero, so the picker opens expanded.
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_MIMO_V25_MODEL_ID)

    // Tall enough for Standard, the last section since 2026-10-14.
    const frame = (await renderSelector(80)).captureCharFrame()
    expect(frame).toContain('STANDARD · Free and low-cost models')
    expectNoPoolHeader(frame)
    expect(frame).not.toContain('used')
    expect(frame).not.toContain('resets in')
  })

  test('sizes the hero card to its content, with no Press-Enter gutter', async () => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
    })
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_MIMO_V25_MODEL_ID)

    const frame = (await renderSelector()).captureCharFrame()
    // trimEnd drops the terminal's blank columns to the right of the card, so
    // what's left ends at the card's own right border.
    const heroRow = (
      frame.split('\n').find((line) => line.includes('› MiMo v2.6 Flash Fast')) ??
      ''
    ).trimEnd()

    expect(frame).not.toContain('Press Enter')
    // The reserved cue gutter used to sit between the last badge and the right
    // border, padding the card out by ~17 columns of empty space. What remains
    // is ordinary slack from the widest row in the set.
    //
    // So this bound tracks the WIDEST ROW, and it moves whenever any row in
    // the set grows. It went 10 -> 14 when GLM 5.3
    // Flash gained a reasoning ladder, which widens its row two different ways:
    // a model with a pinned `reasoningEffort` shows ` · Reasoning: <rung>`, and
    // a model the user has picked a rung for shows ` · Reasoning: <rung>*`
    // whether or not one is pinned (see reasoningSuffixFor). GLM 5.3 Flash has
    // no pinned effort — it runs at the provider's own setting — but an earlier
    // test in this file leaves a saved pick in the store, so the starred form is
    // what is actually being measured here. That is the card sizing itself to
    // its content, which is the behaviour under test.
    //
    // Kept well under 17 deliberately — the number has to stay small enough to
    // fail if the reserved gutter ever comes back, which is the only thing this
    // assertion is really guarding. Widen it again only for a real content
    // change, and check WHICH row got wider before you do.
    // Measured on the WIDEST row (the smallest gap of any card line), not the
    // hero's: NEW now marks only the row a release announces, so the hero is
    // no longer the row that sets the width.
    // 14 -> 15 when fast mode's tagline went from "Parallel agents" to "Fast":
    // its row was the widest, and Terra's row is now the widest visible one.
    const gapToBorder = Math.min(
      ...frame
        .split('\n')
        .map((line) => line.trimEnd())
        .filter((line) => line.startsWith('│') && line.endsWith('│'))
        .map((line) => line.slice(1, -1))
        .filter((inner) => inner.trim())
        .map((inner) => inner.length - inner.trimEnd().length),
    )
    expect(heroRow.endsWith('│')).toBe(true)
    expect(gapToBorder).toBeLessThan(15)
  })
})

describe.each(['full', 'limited'] as const)('FreebuffModelSelector limited-model offer (%s)', (accessTier) => {
  const offerSession = (
    offer: Partial<{
      remaining: number
      total: number
      userRemaining: number
      userResetAt: string | null
    }> = {},
  ) => ({
    status: 'none' as const,
    accessTier,
    limitedModelOffers: [
      {
        model: FREEBUFF_FABLE_5_1_MODEL_ID,
        remaining: 488,
        total: 500,
        userRemaining: 1,
        userResetAt: null,
        ...offer,
      },
    ],
  })

  test('renders nothing when the server sends no offer', async () => {
    // The regression that matters most: a user who is not in the wave must see
    // the picker exactly as it was before the offer existed.
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
    })
    const frame = (await renderSelector()).captureCharFrame()
    expect(frame).not.toContain('LIMITED TRIAL')
    expect(frame).not.toContain('Fable')
  })

  test('renders the offered model with its scarcity and data-use label', async () => {
    useFreebuffSessionStore.getState().setSession(offerSession())
    const frame = (await renderSelector()).captureCharFrame()
    expect(frame).toContain('LIMITED TRIAL')
    expect(frame).toContain('488 of 500 sessions left')
    expect(frame).toContain('Claude Fable 5.1')
    // The disclosure that makes collecting the traces legitimate travels on the
    // row itself, not in a footnote somewhere else.
    expect(frame).toContain('May use data for AI training')
  })

  test('stays visible while collapsed, unlike the ordinary tiers', async () => {
    // The picker opens collapsed for a user already on the recommended model.
    // A wave nobody sees is a wave nobody joins. Read off the constant so the
    // collapsed state survives the next flip of the recommended default.
    useFreebuffModelStore.getState().setSelectedModel(DEFAULT_FREEBUFF_MODEL_ID)
    useFreebuffSessionStore.getState().setSession(offerSession())
    const frame = (await renderSelector()).captureCharFrame()
    expect(frame).toContain('See all')
    expect(frame).toContain('Claude Fable 5.1')
    expect(frame).not.toContain('PREMIUM')
  })

  test('explains a spent personal allowance instead of hiding the row', async () => {
    useFreebuffSessionStore
      .getState()
      .setSession(offerSession({ userRemaining: 0 }))
    const frame = (await renderSelector()).captureCharFrame()
    expect(frame).toContain('Claude Fable 5.1')
    expect(frame).toContain("trial used")
    expect(frame).not.toContain('resets in')
    expect(frame).toContain('1 per user')
  })

  test.each([60, 80, 100])(
    'trial clicks at %s columns start only an unused trial at zero balance',
    async (width) => {
      const starts: string[] = []
      const publish = (userRemaining: number) =>
        useFreebuffSessionStore.getState().setSession({
          ...offerSession({ userRemaining }),
          freebucks: freebucksFixture(0),
        })
      publish(1)
      useFreebuffModelStore
        .getState()
        .setSelectedModel(FREEBUFF_FABLE_5_1_MODEL_ID)
      const setup = await renderSelector(
        40,
        async (model) => {
          starts.push(
            resolveFreebuffModelPickForSession(
              model,
              useFreebuffSessionStore.getState().session,
            ),
          )
        },
        width,
      )
      const clickFable = async () => {
        const y = setup
          .captureCharFrame()
          .split('\n')
          .findIndex((line) => line.includes('Claude Fable'))
        expect(y).toBeGreaterThanOrEqual(0)
        await setup.mockMouse.click(8, y)
        await setup.renderOnce()
      }
      expect(setup.captureCharFrame()).toContain('May use data for AI training')
      await clickFable()
      expect(starts).toEqual([FREEBUFF_FABLE_5_1_MODEL_ID])
      publish(0)
      await setup.renderOnce()
      expect(setup.captureCharFrame()).toContain('trial used')
      await clickFable()
      expect(starts).toHaveLength(1)
    },
  )

  test('drops an offer this build has no catalog entry for', async () => {
    // A server rolling out a model older clients don't know must be a no-op,
    // not a row with a blank name and no data-use warning.
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      limitedModelOffers: [
        {
          model: 'someone/unreleased-model-9',
          remaining: 5,
          total: 50,
          userRemaining: 1,
          userResetAt: new Date(FIXED_NOW_MS + 60_000).toISOString(),
        },
      ],
    })
    const frame = (await renderSelector()).captureCharFrame()
    expect(frame).not.toContain('LIMITED TRIAL')
    expect(frame).not.toContain('unreleased-model-9')
  })

  test('keeps an offered selection instead of repairing it away', async () => {
    // The offer model is not in FREEBUFF_MODELS, so the picker's
    // invalid-selection repair would otherwise bounce the user off the row they
    // just picked.
    useFreebuffSessionStore.getState().setSession(offerSession())
    useFreebuffModelStore.getState().setSelectedModel(FREEBUFF_FABLE_5_1_MODEL_ID)
    await renderSelector()
    expect(getSelectedFreebuffModel()).toBe(FREEBUFF_FABLE_5_1_MODEL_ID)
  })

  test('repairs the selection once the wave ends', async () => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
    })
    useFreebuffModelStore.getState().setSelectedModel(FREEBUFF_FABLE_5_1_MODEL_ID)
    await renderSelector()
    expect(isFreebuffModelId(getSelectedFreebuffModel())).toBe(true)
  })
})

describe('FreebuffModelSelector plan line', () => {
  const PLAN_SESSION = {
    status: 'none',
    accessTier: 'full',
    subscription: {
      tierId: 'starter',
      tiers: [
        {
          id: 'starter',
          displayName: 'Starter',
          priceUsd: 8,
          firstPeriodPriceUsd: 2.5,
          dailySessions: 2,
          fiveDaySessions: 6,
          monthlySessions: 50,
          monthlySpendLimitUsd: 40,
          dailyPremiumSessions: 2,
          disclaimers: [],
          current: true,
          upgrade: false,
          downgrade: false,
        },
      ],
      usage: {
        dayUsed: 1.3,
        dayLimit: 2,
        fiveDayUsed: 3,
        fiveDayLimit: 6,
        monthUsed: 11,
        monthLimit: 50,
        dayPremiumUsed: 1,
        dayPremiumLimit: 2,
        dayResetAt: new Date(FIXED_NOW_MS + 3 * 3600_000).toISOString(),
        periodEndsAt: new Date(FIXED_NOW_MS + 20 * 24 * 3600_000).toISOString(),
        monthSpendUsd: 3.21,
        monthSpendLimitUsd: 40,
      },
    },
  } as never

  test('a subscriber sees their plan windows under the catalog', async () => {
    useFreebuffSessionStore.getState().setSession(PLAN_SESSION)
    const frame = (await renderSelector(48)).captureCharFrame()
    expect(frame).toContain('STARTER PLAN')
    expect(frame).toContain('today 1.3 of 2')
    expect(frame).toContain('week 3 of 6')
    expect(frame).toContain('month 11 of 50')
  })

  test('a blocking limit names itself and its reset', async () => {
    useFreebuffSessionStore.getState().setSession({
      ...(PLAN_SESSION as Record<string, unknown>),
      subscription: {
        ...(PLAN_SESSION as { subscription: Record<string, unknown> })
          .subscription,
        blockedBy: 'daily',
      },
    } as never)
    // The blocking line sits under the whole catalog; 40 rows no longer reach it.
    const frame = (await renderSelector(48)).captureCharFrame()
    expect(frame).toContain("today's plan sessions are used")
    expect(frame).toContain('resets in 3h')
  })

  test('a free account sees its own three windows in the same shape', async () => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      freeWindows: {
        dayUsed: 1,
        dayLimit: 4,
        weekUsed: 3,
        weekLimit: 14,
        monthUsed: 9,
        monthLimit: 40,
        dayResetAt: new Date(FIXED_NOW_MS + 5 * 3600_000).toISOString(),
        monthResetAt: new Date(FIXED_NOW_MS + 20 * 24 * 3600_000).toISOString(),
      },
    } as never)
    // 48 rows: Solar Pro 4's return (2026-09-25) made the full catalog taller
    // than a 40-row frame holds with the plan line above it.
    const frame = (await renderSelector(48)).captureCharFrame()
    expect(frame).toContain(
      'FREE · today 1 of 4 · week 3 of 14 · month 9 of 40',
    )
  })

  test('no plan means no plan line', async () => {
    useFreebuffSessionStore
      .getState()
      .setSession({ status: 'none', accessTier: 'full' } as never)
    const frame = (await renderSelector()).captureCharFrame()
    expect(frame).not.toContain('PLAN ·')
  })
})

describe('GLM selection uses the applicable meter', () => {
  test.each([0, 4, 5, 25])(
    'Freebucks balance %s wins over a contradictory earned quota',
    async (balance) => {
      useFreebuffSessionStore.getState().setSession({
        status: 'none',
        accessTier: 'limited',
        freebucks: freebucksFixture(balance),
        rateLimitsByModel: {
          [FREEBUFF_GLM_V53_FLASH_MODEL_ID]: {
            model: FREEBUFF_GLM_V53_FLASH_MODEL_ID,
            limit: balance >= 5 ? 0 : 1,
            recentCount: 0,
            period: 'pacific_day',
            resetTimeZone: 'America/Los_Angeles',
            resetAt: '2026-09-06T07:00:00.000Z',
            windowHours: 24,
          },
        },
      })
      useFreebuffModelStore
        .getState()
        .setSelectedModel(FREEBUFF_GLM_V53_FLASH_MODEL_ID)
      const setup = await renderSelector()
      await setup.renderOnce()
      // The LIMITED hero (MiMo 2.6 Flash since 2026-09-30) when the balance
      // cannot cover GLM.
      expect(getSelectedFreebuffModel()).toBe(
        balance >= 5
          ? FREEBUFF_GLM_V53_FLASH_MODEL_ID
          : LIMITED_FREEBUFF_HERO_MODEL_ID,
      )
      if (balance >= 5) {
        // GLM is the 1x row, and reads "1x". The balance lives in the header
        // line.
        expect(setup.captureCharFrame()).toContain('› GLM 5.3 Flash')
        expect(setup.captureCharFrame()).toContain('1x')
      }
    },
  )

  test('fresh balances and leaving the audience update selection without remounting', async () => {
    const setBalance = (balance?: number) =>
      useFreebuffSessionStore.getState().setSession({
        status: 'none',
        accessTier: 'limited',
        ...(balance === undefined
          ? {}
          : { freebucks: freebucksFixture(balance) }),
      })
    setBalance(25)
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_GLM_V53_FLASH_MODEL_ID)
    const setup = await renderSelector()
    await setup.renderOnce()
    expect(getSelectedFreebuffModel()).toBe(FREEBUFF_GLM_V53_FLASH_MODEL_ID)
    setBalance(4)
    await setup.renderOnce()
    await setup.renderOnce()
    // The LIMITED hero — see the note in the case above.
    expect(getSelectedFreebuffModel()).toBe(LIMITED_FREEBUFF_HERO_MODEL_ID)
    setBalance(5)
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_GLM_V53_FLASH_MODEL_ID)
    await setup.renderOnce()
    await setup.renderOnce()
    expect(getSelectedFreebuffModel()).toBe(FREEBUFF_GLM_V53_FLASH_MODEL_ID)
    // Off the meter GLM is an ordinary limited row, metered by the limited
    // pool like its neighbours; no earned reward balance gates it any more.
    setBalance()
    await setup.renderOnce()
    await setup.renderOnce()
    expect(getSelectedFreebuffModel()).toBe(FREEBUFF_GLM_V53_FLASH_MODEL_ID)
  })
})

test('GLM Enter submits the exact selected model once while admission is pending', async () => {
  const session = {
    status: 'none' as const,
    accessTier: 'limited' as const,
    freebucks: freebucksFixture(5),
  }
  useFreebuffSessionStore.getState().setSession(session)
  useFreebuffModelStore
    .getState()
    .setSelectedModel(FREEBUFF_GLM_V53_FLASH_MODEL_ID)
  const requested: string[] = []
  let finish!: () => void
  const pending = new Promise<void>((resolve) => {
    finish = resolve
  })
  const setup = await renderSelector(40, async (model) => {
    requested.push(
      resolveFreebuffModelPickForSession(
        model,
        useFreebuffSessionStore.getState().session,
      ),
    )
    await pending
  })
  try {
    await setup.mockInput.pressEnter()
    await setup.renderOnce()
    await setup.mockInput.pressEnter()
    await setup.renderOnce()
    expect(getSelectedFreebuffModel()).toBe(FREEBUFF_GLM_V53_FLASH_MODEL_ID)
    expect(requested).toEqual([FREEBUFF_GLM_V53_FLASH_MODEL_ID])
  } finally {
    finish()
    await pending
  }
})

test('returning to the landing picker keeps the currency until the fresh probe', () => {
  const freebucks = freebucksFixture(5)
  const landing = toLandingSession({
    status: 'ended',
    accessTier: 'limited',
    freebucks,
  })
  expect(landing.freebucks).toEqual(freebucks)
  expect(
    resolveFreebuffModelPickForSession(
      FREEBUFF_GLM_V53_FLASH_MODEL_ID,
      landing,
    ),
  ).toBe(FREEBUFF_GLM_V53_FLASH_MODEL_ID)
})

test('clicking unfunded GLM makes no admission request', async () => {
  useFreebuffSessionStore.getState().setSession({
    status: 'none',
    accessTier: 'limited',
    freebucks: freebucksFixture(4),
  })
  // A non-hero pick, so the picker opens expanded with GLM on screen. MiMo
  // 2.6 Flash was that pick until it became the limited hero (2026-09-30),
  // and again since DeepSeek V4.1 Flash took the hero (2026-11-08).
  useFreebuffModelStore
    .getState()
    .setSelectedModel(FREEBUFF_MIMO_V25_MODEL_ID)
  const requested: string[] = []
  const setup = await renderSelector(40, async (model) => {
    requested.push(model)
  })
  const y = setup
    .captureCharFrame()
    .split('\n')
    .findIndex((line) => line.includes('GLM 5.3 Flash'))
  expect(y).toBeGreaterThanOrEqual(0)
  await setup.mockMouse.click(15, y)
  await setup.renderOnce()
  expect(requested).toEqual([])
  expect(getSelectedFreebuffModel()).toBe(FREEBUFF_MIMO_V25_MODEL_ID)
})

// Gemini 3.8 Flash is PAID-ONLY on every surface since 2026-09-21, and the
// CLI lists it: locked rather than hidden, so the upgrade has something to
// point at. Locked means no price, a "Paid plan" note, and a press that opens
// the plans page and never starts a session. The balance here easily covers
// the row, so what is pinned is the PLAN gate, not the meter.
describe('a paid-only row on an account without a plan', () => {
  const STARTER_PLAN = {
    tierId: 'starter',
    tiers: [
      {
        id: 'starter',
        displayName: 'Starter',
        priceUsd: 8,
        firstPeriodPriceUsd: 2.5,
        dailySessions: 2,
        fiveDaySessions: 6,
        monthlySessions: 50,
        monthlySpendLimitUsd: 40,
        dailyPremiumSessions: 2,
        disclaimers: [],
        current: true,
        upgrade: false,
        downgrade: false,
      },
    ],
    usage: {
      dayUsed: 0,
      dayLimit: 2,
      fiveDayUsed: 0,
      fiveDayLimit: 6,
      monthUsed: 0,
      monthLimit: 50,
      dayPremiumUsed: 0,
      dayPremiumLimit: 2,
      dayResetAt: new Date(FIXED_NOW_MS + 3 * 3600_000).toISOString(),
      periodEndsAt: new Date(FIXED_NOW_MS + 20 * 24 * 3600_000).toISOString(),
      monthSpendUsd: 0,
      monthSpendLimitUsd: 40,
    },
  }
  const renderOnGemini = async (withPlan: boolean) => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      freebucks: freebucksFixture(1_000, {
        [FREEBUFF_GEMINI_38_FLASH_MODEL_ID]: 80,
        [FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID]: 10,
      }),
      ...(withPlan ? { subscription: STARTER_PLAN } : {}),
    } as never)
    // A non-default pick, so the picker opens expanded (MiMo 2.6 Flash, the
    // pick here until 2026-09-30, is the default now and opens collapsed).
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_MIMO_V25_MODEL_ID)
    const requested: string[] = []
    const setup = await renderSelector(40, async (model) => {
      requested.push(model)
    })
    await setup.renderOnce()
    for (let i = 0; i < 20; i++) {
      if (setup.captureCharFrame().includes('› Gemini 3.8 Flash')) break
      flushSync(() => setup.mockInput.pressKey('ARROW_DOWN'))
      await setup.renderOnce()
    }
    expect(setup.captureCharFrame()).toContain('› Gemini 3.8 Flash')
    return { setup, requested }
  }
  const detailLineOf = (frame: string) => {
    const lines = frame.split('\n')
    const row = lines.findIndex((line) => line.includes('Gemini 3.8 Flash'))
    expect(row).toBeGreaterThanOrEqual(0)
    return lines[row + 1] ?? ''
  }

  test('is listed, marked Paid plan, with no price', async () => {
    const { setup } = await renderOnGemini(false)
    const details = detailLineOf(setup.captureCharFrame())
    expect(details).toContain('Paid plan')
    expect(details).not.toMatch(/\d+x\b/)
  })

  test('explains the plan on the first press and starts nothing', async () => {
    const { setup, requested } = await renderOnGemini(false)
    flushSync(() => setup.mockInput.pressEnter())
    await setup.renderOnce()
    const frame = setup.captureCharFrame()
    expect(frame).toContain('Included with a paid plan. Enter opens plans.')
    expect(frame).not.toContain('Not enough hours')
    expect(requested).toEqual([])
  })

  test('opens the plans page on the second press, and starts nothing', async () => {
    const openSpy = spyOn(openUrl, 'safeOpen').mockResolvedValue(true)
    try {
      const { setup, requested } = await renderOnGemini(false)
      flushSync(() => setup.mockInput.pressEnter())
      await setup.renderOnce()
      flushSync(() => setup.mockInput.pressEnter())
      await setup.renderOnce()
      expect(openSpy).toHaveBeenCalledWith('https://freebuff.com/plans')
      expect(requested).toEqual([])
      expect(getSelectedFreebuffModel()).toBe(
        FREEBUFF_MIMO_V25_MODEL_ID,
      )
    } finally {
      openSpy.mockRestore()
    }
  })

  test('is an ordinary priced row for a subscriber, and Enter starts it', async () => {
    const { setup, requested } = await renderOnGemini(true)
    const details = detailLineOf(setup.captureCharFrame())
    expect(details).not.toContain('Paid plan')
    expect(details).toContain('16x')
    flushSync(() => setup.mockInput.pressEnter())
    await setup.renderOnce()
    expect(requested).toEqual([FREEBUFF_GEMINI_38_FLASH_MODEL_ID])
  })
})

// A row the meter cannot cover used to be inert in both directions: the Enter
// handler and the click handler both gated on `isJoinable`, so pressing it did
// nothing at all — no message, no plans link. On a metered account that is the
// whole of what users reported as "I can't change models": the cheapest row
// starts and every dearer one is silent (2026-09-08). The wall now speaks, and
// the second press opens the page that is the only thing which changes the
// answer.
describe('a row the balance cannot cover', () => {
  const renderUnaffordableLuna = async (note?: string) => {
    const fixture = freebucksFixture(10, {
      [FREEBUFF_GPT_6_LUNA_MODEL_ID]: 20,
      [FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID]: 10,
    })
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      freebucks: {
        // The Freebucks wall, not the plan wall: this row must be affordable-
        // in-principle for the balance message to be what the press explains.
        planRequiredModelIds: [],
        ...fixture,
        ...(note ? { daily: { ...fixture.daily, note } } : {}),
      },
    })
    // A non-default pick, so the picker opens expanded.
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_MIMO_V25_MODEL_ID)
    const requested: string[] = []
    const setup = await renderSelector(40, async (model) => {
      requested.push(model)
    })
    await setup.renderOnce()
    // Walk the focus onto Luna rather than assuming where it lands.
    for (let i = 0; i < 12; i++) {
      if (setup.captureCharFrame().includes('› GPT-6 Luna')) break
      flushSync(() => setup.mockInput.pressKey('ARROW_DOWN'))
      await setup.renderOnce()
    }
    expect(setup.captureCharFrame()).toContain('› GPT-6 Luna')
    return { setup, requested }
  }

  test('explains the wall on the first press instead of doing nothing', async () => {
    const { setup, requested } = await renderUnaffordableLuna()
    flushSync(() => setup.mockInput.pressEnter())
    await setup.renderOnce()
    const frame = setup.captureCharFrame()
    expect(frame).toContain(
      'Not enough hours — needs 4 hours, 2 hours left. Enter opens plans.',
    )
    expect(requested).toEqual([])
  })

  test('says the device shares the allowance when the server says so', async () => {
    const { setup, requested } = await renderUnaffordableLuna(
      FREEBUCKS_SHARED_DEVICE_NOTE,
    )
    flushSync(() => setup.mockInput.pressEnter())
    await setup.renderOnce()
    expect(setup.captureCharFrame()).toContain(
      'The accounts on this device share one daily allowance.',
    )
    expect(requested).toEqual([])
  })

  test('opens the plans page on the second press, and starts nothing', async () => {
    const openSpy = spyOn(openUrl, 'safeOpen').mockResolvedValue(true)
    try {
      const { setup, requested } = await renderUnaffordableLuna()
      flushSync(() => setup.mockInput.pressEnter())
      await setup.renderOnce()
      flushSync(() => setup.mockInput.pressEnter())
      await setup.renderOnce()
      expect(openSpy).toHaveBeenCalledWith('https://freebuff.com/plans')
      expect(requested).toEqual([])
      expect(getSelectedFreebuffModel()).toBe(
        FREEBUFF_MIMO_V25_MODEL_ID,
      )
    } finally {
      openSpy.mockRestore()
    }
  })

  test('a pending paywall clears when the balance refresh makes the row affordable', async () => {
    const { setup, requested } = await renderUnaffordableLuna()
    flushSync(() => setup.mockInput.pressEnter())
    await setup.renderOnce()
    expect(setup.captureCharFrame()).toContain('Not enough hours')
    expect(requested).toEqual([])

    flushSync(() => useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      freebucks: {
        // Same viewer as the fixture above: nothing plan-locked for them.
        planRequiredModelIds: [],
        ...freebucksFixture(25, {
          [FREEBUFF_GPT_6_LUNA_MODEL_ID]: 20,
          [FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID]: 10,
        }),
      },
    }))
    await setup.renderOnce()
    const frame = setup.captureCharFrame()
    expect(frame).toContain('› GPT-6 Luna')
    expect(frame).toMatch(/│ +4x/)
    expect(frame).not.toContain('Not enough hours')
    expect(requested).toEqual([])

    flushSync(() => setup.mockInput.pressEnter())
    await setup.renderOnce()
    expect(requested).toEqual([FREEBUFF_GPT_6_LUNA_MODEL_ID])
  })

  test('a row closed for the hour stays inert — no wall to raise', async () => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      freebucks: freebucksFixture(10, {
        [FREEBUFF_GPT_6_LUNA_MODEL_ID]: 20,
      }),
    })
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_MIMO_V25_MODEL_ID)
    const setup = await renderSelector()
    await setup.renderOnce()
    // Nothing is asking anything before a press; the assertion above is what
    // makes the two cases distinguishable at all.
    expect(setup.captureCharFrame()).not.toContain(
      'Not enough hours',
    )
  })
})

test.each([false, true])(
  'Freebucks does not change Luna plan access (paid=%s)',
  async (paid) => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'limited',
      freebucks: freebucksFixture(25, { [FREEBUFF_GPT_6_LUNA_MODEL_ID]: 20 }),
      ...(paid ? { subscription: { tierId: 'starter', tiers: [] } } : {}),
    })
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_GPT_6_LUNA_MODEL_ID)
    const setup = await renderSelector()
    await setup.renderOnce()
    // Unpaid at limited access repairs onto the LIMITED hero: Luna is listed
    // there since 2026-09-30, but LOCKED (no plan-lock list arrived here, so
    // the tier's own fallback, FREEBUFF_LIMITED_TIER_PLAN_ONLY_MODEL_IDS,
    // decides), and a locked row is never a selection the picker keeps.
    expect(getSelectedFreebuffModel()).toBe(
      paid ? FREEBUFF_GPT_6_LUNA_MODEL_ID : LIMITED_FREEBUFF_HERO_MODEL_ID,
    )
    if (paid) expect(setup.captureCharFrame()).toContain('GPT-6 Luna')
    else expect(setup.captureCharFrame()).not.toContain('› GPT-6 Luna')
  },
)

test('quota-exempt Luna remains selected at zero Freebucks', async () => {
  useFreebuffSessionStore.getState().setSession({
    status: 'none',
    accessTier: 'full',
    freebucks: {
      planRequiredModelIds: [],
      ...freebucksFixture(0, { [FREEBUFF_GPT_6_LUNA_MODEL_ID]: 20 }),
      quotaExempt: true,
    },
  })
  useFreebuffModelStore
    .getState()
    .setSelectedModel(FREEBUFF_GPT_6_LUNA_MODEL_ID)
  const setup = await renderSelector()
  await setup.renderOnce()
  expect(getSelectedFreebuffModel()).toBe(FREEBUFF_GPT_6_LUNA_MODEL_ID)
})

test('the collapsed picker recommends affordable GLM when the default costs too much', async () => {
  useFreebuffSessionStore.getState().setSession({
    status: 'none',
    accessTier: 'limited',
    freebucks: freebucksFixture(5, {
      [DEFAULT_FREEBUFF_MODEL_ID]: 15,
      [FREEBUFF_MIMO_V25_MODEL_ID]: 10,
      [FREEBUFF_GLM_V53_FLASH_MODEL_ID]: 5,
      [FREEBUFF_SOLAR_MINI_4_MODEL_ID]: 5,
    }),
  })
  useFreebuffModelStore.getState().setSelectedModel(DEFAULT_FREEBUFF_MODEL_ID)
  const requested: string[] = []
  const setup = await renderSelector(40, async (model) => {
    requested.push(model)
  })
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain('GLM 5.3 Flash')
  expect(getSelectedFreebuffModel()).toBe(FREEBUFF_GLM_V53_FLASH_MODEL_ID)
  await setup.mockInput.pressEnter()
  await setup.renderOnce()
  expect(requested).toEqual([FREEBUFF_GLM_V53_FLASH_MODEL_ID])
})

test('a funded Luna row does not show its exhausted legacy quota in the section header', async () => {
  const id = FREEBUFF_GPT_6_LUNA_MODEL_ID
  useFreebuffSessionStore.getState().setSession({
    status: 'none',
    accessTier: 'full',
    // Empty = "no row is plan-locked for this viewer", the server's verdict
    // for a US account. Without it the Luna row is drawn locked and priceless.
    freebucks: {
      ...freebucksFixture(25, { [id]: 20 }),
      planRequiredModelIds: [],
    },
    rateLimitsByModel: {
      [id]: {
        model: id,
        limit: 1,
        recentCount: 1,
        pool: 'premium',
        period: 'pacific_day',
        resetTimeZone: 'America/Los_Angeles',
        resetAt: '2026-09-06T07:00:00.000Z',
        windowHours: 24,
      },
    },
  })
  useFreebuffModelStore.getState().setSelectedModel(id)
  const setup = await renderSelector()
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain('4x')
  expect(setup.captureCharFrame()).not.toContain('1 of 1 used')
  expect(getSelectedFreebuffModel()).toBe(id)
})

test.each([
  { at: '2026-09-08T07:00:00Z', before: 0, price: 5, balance: 5 },
  { at: '2026-09-14T03:46:00Z', before: 5, price: 10, balance: 9 },
  { at: '2026-09-14T03:46:00Z', before: 5, price: 10, balance: 10 },
])('an open Solar CLI picker updates price and purchase affordability: %j', async ({ at, before, price, balance }) => {
  const SOLAR = FREEBUFF_SOLAR_MINI_4_MODEL_ID
  const cutoff = Date.parse(at)
  const clock = spyOn(Date, 'now').mockReturnValue(cutoff - 137)
  const realTimeout = globalThis.setTimeout
  let wake: (() => void) | undefined
  const timerSpy = spyOn(globalThis, 'setTimeout').mockImplementation(((
    fn: () => void,
    ms: number,
    ...args: unknown[]
  ) => {
    if (ms === 137) wake = fn
    return realTimeout(fn, ms, ...args)
  }) as typeof setTimeout)
  const requested: string[] = []
  try {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier: 'full',
      freebucks: {
        ...freebucksFixture(balance, {
          [DEFAULT_FREEBUFF_MODEL_ID]: 15,
          [FREEBUFF_GLM_V53_FLASH_MODEL_ID]: 5,
          [SOLAR]: before,
        }),
        // Solar Mini 4's recorded schedule, replayed on the row that replaced
        // it in the picker (2026-09-23): the mechanism under test is generic,
        // and a retired row no longer renders.
        priceChanges: SOLAR_PRICE_CHANGES.filter(
          (change) => Date.parse(change.at) >= cutoff,
        ).map((change) => ({ ...change, modelId: SOLAR })),
      },
    })
    useFreebuffModelStore
      .getState()
      .setSelectedModel(SOLAR)
    // 48 rows: the expanded catalog outgrew 40 when Solar Pro 4 returned.
    // 50 rows once FREEBUFF_ENABLE_FAST_MODE_IN_UI lists DeepSeek V4.1 Flash
    // Fast: that row makes the expanded catalog two lines taller.
    // Five more for the three section headers and the gaps between them, and
    // one for Solar Pro 4's "Promotional" line (2026-10-05), and four for
    // GPT-6.1 Terra's card (2026-10-26), and two for GPT-6 Luna's "Paid plan"
    // line and Powerful's taller in-view block (2026-11-06).
    const setup = await renderSelector(FREEBUFF_ENABLE_FAST_MODE_IN_UI ? 62 : 60, async (model) => {
      requested.push(model)
    })
    expect(wake).toBeDefined()
    // Expand if the affordable recommendation initially collapsed the catalog.
    if (!setup.captureCharFrame().includes('Show fewer')) {
      await setup.mockInput.pressArrow('down')
      await setup.renderOnce()
      await new Promise((resolve) => realTimeout(resolve, 20))
      await setup.mockInput.pressEnter()
      await setup.renderOnce()
      await new Promise((resolve) => realTimeout(resolve, 20))
      await setup.renderOnce()
    }
    expect(setup.captureCharFrame()).toContain('Show fewer')
    flushSync(() => {
      clock.mockReturnValue(cutoff)
      wake!()
    })
    await setup.renderOnce()
    // Every priced row reads as its multiplier, a 1x row (5) included.
    expect(setup.captureCharFrame()).toMatch(
      new RegExp(`Solar Mini 4\\.5[^\\n]*\\n[^\\n]*${price / 5}x`),
    )
    // Return to Solar if the price increase moved focus to a cheaper model.
    for (let i = 0; i < 12; i++) {
      if (setup.captureCharFrame().includes('› Solar Mini 4.5')) break
      flushSync(() => setup.mockInput.pressKey('ARROW_DOWN'))
      await setup.renderOnce()
    }
    expect(setup.captureCharFrame()).toContain('› Solar Mini 4.5')
    flushSync(() => setup.mockInput.pressEnter())
    await setup.renderOnce()
    if (balance < price) {
      expect(requested).toEqual([])
      expect(setup.captureCharFrame()).toContain('Not enough hours')
    } else {
      expect(requested).toEqual([SOLAR])
    }
  } finally {
    cleanupRenderer?.()
    cleanupRenderer = undefined
    timerSpy.mockRestore()
    clock.mockRestore()
  }
})

describe('FreebuffModelSelector limited upgrade CTA', () => {
  // The prompt arrives ON THE WIRE (`freebucks.upgrade`), computed by the
  // server for the account; the picker only draws what it is sent. So these
  // tests drive the wire field directly — a literal here is the wire contract,
  // not a second copy of the marketing arithmetic.
  const LIMITED_OFFER = {
    kind: 'limited_offer' as const,
    modelId: FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID,
    cta: 'Get 7x usage for $5',
    tooltip:
      'DeepSeek V4.1 Flash: 7 hours a day on Starter instead of 1 hour for free. $5 first month, $8/mo after.',
  }
  const renderWith = async (
    upgrade: typeof LIMITED_OFFER | undefined,
    accessTier: 'limited' | 'full' = 'limited',
  ) => {
    useFreebuffSessionStore.getState().setSession({
      status: 'none',
      accessTier,
      subscription: { tierId: null, tiers: [] },
      freebucks: {
        ...freebucksFixture(25, { [FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID]: 25 }),
        ...(upgrade ? { upgrade } : {}),
      },
    })
    useFreebuffModelStore
      .getState()
      .setSelectedModel(FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID)
    const setup = await renderSelector(40)
    // Expand so every row is on screen regardless of which one the landing
    // repair settled on.
    const toggleY = setup
      .captureCharFrame()
      .split('\n')
      .findIndex((line) => line.includes('See all'))
    if (toggleY >= 0) {
      await setup.mockMouse.click(15, toggleY)
      await setup.renderOnce()
    }
    return setup.captureCharFrame()
  }

  test('draws the offer the server sent, on the row it names', async () => {
    const frame = await renderWith(LIMITED_OFFER)
    expect(frame).toContain('Get 7x usage for $5')
  })

  test('draws nothing when the server sent no prompt (subscriber, no plans audience, old server)', async () => {
    expect(await renderWith(undefined)).not.toContain('usage for $')
  })

  test('draws nothing on a row the offer does not name', async () => {
    const frame = await renderWith({ ...LIMITED_OFFER, modelId: FREEBUFF_MIMO_V25_MODEL_ID })
    const deepseekRow = frame.split('\n').find((line) => line.includes('DeepSeek V4.1 Flash')) ?? ''
    expect(deepseekRow).not.toContain('usage for $')
  })

  test('ignores a full-access "Upgrade" prompt, which belongs to the composer', async () => {
    expect(
      await renderWith({ ...LIMITED_OFFER, kind: 'upgrade' as never, modelId: undefined as never }, 'full'),
    ).not.toContain('usage for $')
  })
})

describe('unavailable balances in the mounted CLI picker', () => {
  test.each(['full', 'limited'] as const)(
    '%s: fresh admission requires confirmation and ignores exhausted legacy quotas',
    async (accessTier) => {
      const id = FREEBUFF_GLM_V53_FLASH_MODEL_ID
      const pending = {
        status: 'none' as const,
        accessTier,
        freebucks: null,
        rateLimitsByModel: {
          [id]: {
            model: id,
            limit: 0,
            recentCount: 0,
            period: 'pacific_day' as const,
            resetTimeZone: 'America/Los_Angeles',
            resetAt: '2027-01-01',
            windowHours: 24,
          },
        },
      }
      useFreebuffSessionStore.getState().setSession(pending)
      useFreebuffModelStore.getState().setSelectedModel(id)
      const requests: string[] = []
      // Tall enough for the expanded list: GLM is no longer the default
      // (2026-09-30), so the picker opens expanded on it and the balance line
      // sits below every row.
      const setup = await renderSelector(80, async (model) => {
        requests.push(
          resolveFreebuffModelPickForSession(
            model,
            useFreebuffSessionStore.getState().session,
          ),
        )
      })
      expect(getSelectedFreebuffModel()).toBe(id)
      expect(setup.captureCharFrame()).toContain(
        'Balance temporarily unavailable',
      )
      expect(setup.captureCharFrame()).not.toContain('0 of 0')
      flushSync(() => setup.mockInput.pressEnter())
      await setup.renderOnce()
      expect(requests).toEqual([])
      expect(setup.captureCharFrame()).toContain('Balance unavailable')
      flushSync(() => setup.mockInput.pressEnter())
      await setup.renderOnce()
      expect(requests).toEqual([id])
      // A poll recovers the open control without remounting or changing its model.
      useFreebuffSessionStore
        .getState()
        .setSession({ ...pending, freebucks: freebucksFixture(5) })
      await setup.renderOnce()
      expect(setup.captureCharFrame()).not.toContain('unavailable')
      expect(setup.captureCharFrame()).toContain('1:00/5:00 hours daily')
      flushSync(() => setup.mockInput.pressEnter())
      await setup.renderOnce()
      expect(requests).toEqual([id, id])
      const known = freebucksFixture(5)
      useFreebuffSessionStore.getState().setSession({
        ...pending,
        freebucks: {
          ...known,
          daily: { ...known.daily, remaining: 0 },
          wallet: { ...known.wallet, balance: 5 },
        },
      })
      await setup.renderOnce()
      flushSync(() => setup.mockInput.pressEnter())
      await setup.renderOnce()
      expect(requests).toEqual([id, id])
      expect(setup.captureCharFrame()).toContain(
        'Enter uses 1 hour from your wallet',
      )
      flushSync(() => setup.mockInput.pressEnter())
      await setup.renderOnce()
      expect(requests).toEqual([id, id, id])
    },
  )

  test.each(['full', 'limited'] as const)(
    '%s: paid reuse is accessible until expiry, then asks before admission',
    async (accessTier) => {
      const id = FREEBUFF_GLM_V53_FLASH_MODEL_ID
      const live = {
        status: 'active' as const,
        accessTier,
        model: id,
        instanceId: 'paid-picker',
        admittedAt: new Date(FIXED_NOW_MS - 30_000).toISOString(),
        remainingMs: 30_000,
        expiresAt: new Date(FIXED_NOW_MS + 30_000).toISOString(),
        freebucks: null,
      }
      useFreebuffSessionStore.getState().setSession(live)
      useFreebuffModelStore.getState().setSelectedModel(id)
      const requests: string[] = []
      const setup = await renderSelector(40, async (model) => {
        requests.push(model)
      })
      flushSync(() => setup.mockInput.pressEnter())
      await setup.renderOnce()
      expect(requests).toEqual([id])
      // Even a known zero balance cannot hide a paid reuse.
      useFreebuffSessionStore
        .getState()
        .setSession({ ...live, freebucks: freebucksFixture(0) })
      await setup.renderOnce()
      flushSync(() => setup.mockInput.pressEnter())
      await setup.renderOnce()
      expect(requests).toEqual([id, id])
      useFreebuffSessionStore.getState().setSession({
        ...live,
        expiresAt: new Date(FIXED_NOW_MS).toISOString(),
      })
      await setup.renderOnce()
      flushSync(() => setup.mockInput.pressEnter())
      await setup.renderOnce()
      expect(requests).toHaveLength(2)
      expect(setup.captureCharFrame()).toContain('Balance unavailable')
      flushSync(() => setup.mockInput.pressEnter())
      await setup.renderOnce()
      expect(requests).toEqual([id, id, id])
    },
  )

  test('returning to the landing picker preserves null rather than reviving the legacy meter', () => {
    expect(
      toLandingSession({ status: 'ended', freebucks: null }).freebucks,
    ).toBeNull()
    expect(toLandingSession({ status: 'ended' }).freebucks).toBeUndefined()
  })
})


test.each(['full', 'limited'] as const)(
  '%s earned grants offer confirmation without inflating the CLI balance',
  async (accessTier) => {
    const id = FREEBUFF_GLM_V53_FLASH_MODEL_ID
    useFreebuffSessionStore
      .getState()
      .setSession({
        status: 'none',
        accessTier,
        freebucks: { ...freebucksFixture(0), claimableGrantFreebucks: 15 },
      })
    useFreebuffModelStore.getState().setSelectedModel(id)
    const picked: string[] = []
    const setup = await renderSelector(40, async (model) => {
      picked.push(model)
    })
    flushSync(() => setup.mockInput.pressEnter())
    await setup.renderOnce()
    expect(picked).toEqual([])
    expect(setup.captureCharFrame()).toContain(
      'Claim earned hours on admission, then spend 1 hour on this session.',
    )
    expect(getFreebucksInfo(useFreebuffSessionStore.getState().session!)?.balance).toBe(
      0,
    )
    flushSync(() => setup.mockInput.pressEnter())
    await setup.renderOnce()
    expect(picked).toEqual([id])
  },
)


test('chat picker selects without admitting or asking to spend wallet funds', async () => {
  const model = FREEBUFF_MIMO_V25_MODEL_ID
  useFreebuffSessionStore.getState().setSession({
    status: 'none', accessTier: 'full',
    freebucks: { ...freebucksFixture(0, { [model]: 5 }), balance: 10, wallet: { balance: 10, monthlyBonus: 0 } },
  })
  useFreebuffModelStore.getState().setSelectedModel(model)
  const selected: string[] = []
  const admitted: string[] = []
  const setup = await renderSelector(40, async (id) => { admitted.push(id) }, 100, FIXED_NOW_MS, (id) => { selected.push(id) })
  flushSync(() => setup.mockInput.pressEnter())
  expect(selected).toEqual([model])
  expect(admitted).toEqual([])
  expect(setup.captureCharFrame()).not.toContain('Enter uses')
})

test.each(['model', 'reasoning'] as const)('%s entry edits reasoning and Escape returns without selecting', async (initialView) => {
  const model = FREEBUFF_GLM_V53_FLASH_MODEL_ID
  const { reasoningEffortByModel: previous, setReasoningEffort } = useFreebuffModelStore.getState()
  useFreebuffSessionStore.getState().setSession({ status: 'none', accessTier: 'full' })
  useFreebuffModelStore.setState({ selectedModel: model, reasoningEffortByModel: {} })
  const selected: string[] = []
  const setup = await renderSelector(40, undefined, 120, FIXED_NOW_MS, (id) => selected.push(id), initialView)
  const persist = spyOn(useFreebuffModelStore.getState(), 'setReasoningEffort').mockImplementation((id, effort) => {
    useFreebuffModelStore.setState({ reasoningEffortByModel: effort ? { [id]: effort } : {} })
  })
  try {
    if (initialView === 'model') flushSync(() => setup.mockInput.pressKey('TAB'))
    await setup.renderOnce()
    expect(setup.captureCharFrame()).toContain('GLM 5.3 Flash • Reasoning')
    flushSync(() => setup.mockInput.pressKey('ESCAPE'))
    await setup.renderOnce()
    expect(setup.captureCharFrame()).not.toContain('↑↓ choose · Enter save')
    expect(selected).toEqual([])
    flushSync(() => setup.mockInput.pressKey('TAB'))
    await setup.renderOnce()
    flushSync(() => setup.mockInput.pressKey('ARROW_UP'))
    await setup.renderOnce()
    flushSync(() => setup.mockInput.pressEnter())
    await setup.renderOnce()
    expect(persist).toHaveBeenCalledTimes(1)
    expect(selected).toEqual([])
    flushSync(() => setup.mockInput.pressEnter())
    expect(selected).toEqual([model])
  } finally {
    persist.mockRestore()
    // mockRestore only patches the spied state object; setState copied the mock on.
    useFreebuffModelStore.setState({ reasoningEffortByModel: previous, setReasoningEffort })
  }
})

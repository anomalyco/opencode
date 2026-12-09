/**
 * The VM layer of the sponsored-proposal conformance matrix (COD-376).
 *
 * VM-1..VM-28 are these `test(...)` cases in file order, and the IDs are in
 * the names so a surface's report can cite them. These run ONCE, here: the
 * view model is shared, and a surface that re-implemented them would be
 * asserting against its own copy of the state machine rather than the one
 * every surface renders.
 */
import { describe, expect, test } from 'bun:test'

import {
  FIXTURE_ADVERTISER_CTA_URL,
  FIXTURE_PR_URL,
  HOSTILE_PR_URLS,
  MALFORMED_LOGO_TOKENS,
  VALID_LOGO_TOKEN,
} from './__fixtures__/sponsored-proposal-rows'
import {
  SPONSORED_STATE_TITLE,
  SPONSORED_STEP_STATE_LABEL,
  isSponsoredProposalStepState,
  sponsoredStepsNeedingYou,
  sponsoredProposalAction,
  sponsoredProposalMenu,
  sponsoredProposalMinimized,
  sponsoredProposalViewModel,
  type SponsoredProposalRow,
  type SponsoredProposalState,
} from './sponsored-proposal-view'
import { sponsoredProgressPill } from './sponsored-offer-plan'

const ALL_STATES: SponsoredProposalState[] = [
  'offered',
  'accepted',
  'running',
  'committed',
  'landed',
  'failed',
  'merged',
]

const row = (
  overrides: Partial<SponsoredProposalRow>,
): SponsoredProposalRow => ({
  state: 'offered',
  advertiser_name: 'Acme Deploys',
  headline: 'Add one-click deploys to this project',
  body: 'A sponsored agent can wire Acme Deploys into your repo on its own branch.',
  ...overrides,
})

const view = (overrides: Partial<SponsoredProposalRow>) =>
  sponsoredProposalViewModel(row(overrides))

const kinds = (overrides: Partial<SponsoredProposalRow>) =>
  view(overrides).actions.map((action) => action.kind)

describe('state copy', () => {
  test('VM-1 every state names its own outcome', () => {
    for (const state of ALL_STATES) {
      expect(view({ state }).title).toBe(SPONSORED_STATE_TITLE[state])
      expect(view({ state }).title.length).toBeGreaterThan(0)
    }
  })

  // The state COD-279 exists for: the run finished and stopped, and nothing
  // here may read as though a pull request is pending.
  test('VM-2 committed names the outcome, not a next step', () => {
    expect(view({ state: 'committed' }).title).toBe(
      'Done — committed to its own branch',
    )
    expect(view({ state: 'committed' }).title).not.toContain('running')
  })
})

describe('setup handoff', () => {
  test('VM-44 agent-managed conversions do not repeat the account handoff after delivery', () => {
    for (const state of [
      'delivered',
      'committed',
      'landed',
      'merged',
    ] as const) {
      expect(
        view({ state, agent_managed_conversion: true }).setupGuide,
      ).toBeNull()
      expect(view({ state }).setupGuide).not.toBeNull()
    }
  })
  test('VM-33 prompts before merge without claiming an already-merged PR is pending', () => {
    for (const state of ['committed', 'landed'] as const) {
      expect(view({ state }).setupGuide?.eyebrow).toBe('Before you merge')
    }
    expect(view({ state: 'merged' }).setupGuide?.eyebrow).toBe('Finish setup')
  })
  test('VM-34 execution completion exposes guidance without asserting activation', () => {
    for (const state of ['committed', 'landed', 'merged'] as const) {
      const model = view({
        state,
        advertiser_cta_url: FIXTURE_ADVERTISER_CTA_URL,
      })
      expect(model.setupGuide?.steps.map((step) => step.title)).toEqual([
        '1. Review the code',
        '2. Set up your account',
        '3. Verify in your app',
      ])
      expect(model.setupGuide?.verificationNote).toContain('not recorded')
      expect(model.steps).toEqual([])
      expect(model.doneStepCount).toBe(0)
      expect(sponsoredProposalAction(model, 'open-advertiser')?.href).toBe(
        FIXTURE_ADVERTISER_CTA_URL,
      )
    }
  })

  test('VM-35 does not offer setup before code is ready or after failure', () => {
    for (const state of ['offered', 'accepted', 'running', 'failed'] as const) {
      const model = view({
        state,
        advertiser_cta_url: FIXTURE_ADVERTISER_CTA_URL,
      })
      expect(model.setupGuide).toBeNull()
      expect(sponsoredProposalAction(model, 'open-advertiser')).toBeNull()
    }
  })

  test('VM-36 missing or unsafe tracking links leave instructions without inventing a destination', () => {
    for (const advertiser_cta_url of [undefined, ...HOSTILE_PR_URLS]) {
      const model = view({ state: 'committed', advertiser_cta_url })
      expect(model.setupGuide).not.toBeNull()
      expect(model.advertiserCtaHref).toBeNull()
      expect(sponsoredProposalAction(model, 'open-advertiser')).toBeNull()
    }
  })

  test('VM-37 frozen criteria expose verify-again and keep setup guidance unclaimed', () => {
    const model = view({
      state: 'committed',
      advertiser_cta_url: FIXTURE_ADVERTISER_CTA_URL,
      acceptance_criteria_sha256: 'a'.repeat(64),
      latest_verification: {
        attempt_id: 'p1:1',
        sequence: 1,
        overall: 'inconclusive',
        user_facing: 'setup_needed',
        stale: false,
        missing: ['Live authentication has not been observed.'],
      },
    })
    expect(model.setupGuide?.verificationNote).toContain('not recorded')
    expect(model.verification).toEqual({
      userFacing: 'setup_needed',
      label: 'Setup needed',
      overall: 'inconclusive',
      stale: false,
      completedAt: null,
      missing: ['Live authentication has not been observed.'],
      canRecheck: true,
    })
    expect(sponsoredProposalAction(model, 'verify-again')?.label).toBe(
      'Verify again',
    )
  })

  test('VM-38 a run with no rubric shows no verdict, even with a stored no-contract result', () => {
    // A campaign with no success criteria had nothing to check. The panel is
    // absent rather than "Couldn't verify", which reads as a failed check.
    const noContractResult = {
      attempt_id: 'p1:1',
      sequence: 1,
      overall: 'inconclusive',
      user_facing: 'couldnt_verify',
      stale: false,
      missing: ['This run has no frozen acceptance-criteria contract.'],
    }
    for (const state of ALL_STATES) {
      for (const latest_verification of [undefined, noContractResult]) {
        const model = view({ state, latest_verification })
        expect(model.verification).toBeNull()
        expect(sponsoredProposalAction(model, 'verify-again')).toBeNull()
      }
    }
    // The setup card is unaffected: it is instructions, not a verdict.
    expect(view({ state: 'landed' }).setupGuide).not.toBeNull()
  })

  test("VM-39 an inconclusive check against a frozen contract still says Couldn't verify", () => {
    const model = view({
      state: 'landed',
      acceptance_criteria_sha256: 'a'.repeat(64),
      latest_verification: {
        attempt_id: 'p1:2',
        sequence: 2,
        overall: 'inconclusive',
        user_facing: 'couldnt_verify',
        stale: false,
        missing: ['The live service could not be reached.'],
      },
    })
    expect(model.verification).toEqual({
      userFacing: 'couldnt_verify',
      label: "Couldn't verify",
      overall: 'inconclusive',
      stale: false,
      completedAt: null,
      missing: ['The live service could not be reached.'],
      canRecheck: true,
    })
    expect(sponsoredProposalAction(model, 'verify-again')?.label).toBe(
      'Verify again',
    )
    // And before the first attempt finishes, a contract run reads as pending.
    expect(
      view({ state: 'landed', acceptance_criteria_sha256: 'a'.repeat(64) })
        .verification?.userFacing,
    ).toBe('pending')
  })
})

describe('steps', () => {
  const STEPS = [
    { text: 'Install the SDK', state: 'done' as const },
    { text: 'Wire the deploy hook', state: 'active' as const },
    { text: 'Open a pull request', state: 'pending' as const },
  ]

  test('VM-3 counts the done steps for the progress counter', () => {
    const model = view({ state: 'running', steps: STEPS })
    expect(model.steps).toEqual(STEPS)
    expect(model.doneStepCount).toBe(1)
  })

  test('VM-4 absent steps are an empty list, not undefined', () => {
    expect(view({ state: 'running' }).steps).toEqual([])
    expect(view({ state: 'running' }).doneStepCount).toBe(0)
  })

  test('VM-5 reads in the todo-dock vocabulary, needs_you included', () => {
    expect(SPONSORED_STEP_STATE_LABEL).toEqual({
      pending: 'Pending',
      active: 'In progress',
      needs_you: 'Needs you',
      done: 'Done',
    })

    // A run waiting on the user marks the step in progress as needs_you
    // (COD-828). One test, not two: the conformance matrix pins the VM count.
    const steps = [
      { text: 'Install the SDK', state: 'done' as const },
      { text: 'Connect your account', state: 'active' as const },
      { text: 'Wire the client', state: 'pending' as const },
    ]
    expect(sponsoredStepsNeedingYou(steps, true).map((s) => s.state)).toEqual([
      'done',
      'needs_you',
      'pending',
    ])
    expect(sponsoredStepsNeedingYou(steps, false)).toEqual(steps)
    // Nothing in progress yet: the first pending step is the one waiting.
    expect(
      sponsoredStepsNeedingYou(
        [
          { text: 'a', state: 'done' },
          { text: 'b', state: 'pending' },
          { text: 'c', state: 'pending' },
        ],
        true,
      ).map((s) => s.state),
    ).toEqual(['done', 'needs_you', 'pending'])
    // Already marked by the reporter: left alone, never a second one.
    const marked = [
      { text: 'a', state: 'needs_you' as const },
      { text: 'b', state: 'active' as const },
    ]
    expect(sponsoredStepsNeedingYou(marked, true)).toEqual(marked)
    expect(sponsoredStepsNeedingYou([], true)).toEqual([])

    for (const state of ['pending', 'active', 'needs_you', 'done'])
      expect(isSponsoredProposalStepState(state)).toBe(true)
    for (const state of ['blocked', '', null, 3])
      expect(isSponsoredProposalStepState(state)).toBe(false)
  })
})

describe('actions', () => {
  test('VM-6 offered leads with accept', () => {
    const accept = sponsoredProposalAction(view({}), 'accept')
    expect(accept?.label).toBe('Set it up for me')
    expect(accept?.primary).toBe(true)
  })

  test('VM-7 accepted and failed offer no answer beyond the decline', () => {
    for (const state of ['accepted', 'failed'] as const) {
      expect(kinds({ state })).toEqual([
        'dismiss',
        'never-advertiser',
        'report',
        'opt-out',
      ])
    }
  })

  // Every state declines the same way, and this is the only decline.
  test('VM-8 dismiss is available in every state and is not destructive', () => {
    for (const state of ALL_STATES) {
      const dismiss = sponsoredProposalAction(view({ state }), 'dismiss')
      expect(dismiss?.label).toBe('Dismiss sponsored proposal')
      expect(dismiss?.destructive).toBeUndefined()
    }
  })

  // Turning a channel off for good is a different weight of answer from
  // declining one offer.
  test('VM-9 the standing channel controls are available in every state', () => {
    for (const state of ALL_STATES) {
      const model = view({ state })
      expect(
        sponsoredProposalAction(model, 'report')?.destructive,
      ).toBeUndefined()
      expect(sponsoredProposalAction(model, 'never-advertiser')).toEqual({
        kind: 'never-advertiser',
        label: 'Never show Acme Deploys',
        destructive: true,
      })
      expect(sponsoredProposalAction(model, 'opt-out')?.destructive).toBe(true)
    }
  })

  test('VM-10 running offers the live view only once a thread exists', () => {
    expect(
      sponsoredProposalAction(
        view({ state: 'running', thread_ref: 'thread-1' }),
        'view-run',
      )?.label,
    ).toBe('Watch this run')
    expect(kinds({ state: 'running' })).not.toContain('view-run')
  })

  // The PR is the user's decision, so `committed` offers to make one and
  // claims none exists.
  test('VM-11 committed offers the PR decision and the read-only view', () => {
    const model = view({
      state: 'committed',
      branch: 'sponsored/acme-deploys',
      thread_ref: 'thread-1',
    })
    expect(sponsoredProposalAction(model, 'create-pull-request')).toEqual({
      kind: 'create-pull-request',
      label: 'Create pull request',
      primary: true,
    })
    expect(sponsoredProposalAction(model, 'view-run')?.label).toBe(
      'View what it did',
    )
    expect(sponsoredProposalAction(model, 'open-pull-request')).toBeNull()
  })

  test('VM-12 committed still offers the PR decision with no thread to view', () => {
    expect(kinds({ state: 'committed' })).toContain('create-pull-request')
    expect(kinds({ state: 'committed' })).not.toContain('view-run')
  })

  // Opening the PR must not take the read-only view away.
  test('VM-13 the read-only view survives into landed', () => {
    const model = view({
      state: 'landed',
      thread_ref: 'thread-1',
      pr_url: 'https://github.com/x/y/pull/7',
    })
    expect(sponsoredProposalAction(model, 'view-run')?.label).toBe(
      'View what it did',
    )
    expect(sponsoredProposalAction(model, 'open-pull-request')?.label).toBe(
      'Review the pull request',
    )
  })

  // One kind, two labels: reviewing a PR the user has not seen and revisiting
  // one that already merged are different sentences.
  test('VM-14 merged links the merged PR under its own label', () => {
    const model = view({
      state: 'merged',
      pr_url: 'https://github.com/x/y/pull/7',
    })
    expect(sponsoredProposalAction(model, 'open-pull-request')).toEqual({
      kind: 'open-pull-request',
      label: 'view on GitHub',
      href: 'https://github.com/x/y/pull/7',
    })
    expect(kinds({ state: 'merged' })).not.toContain('view-run')
  })
})

/**
 * `pr_url` is the one field on this record that becomes a capability rather
 * than text. The row is written by the sponsored run, so a surface that reads
 * it raw would hand a hostile scheme to a link the user has every reason to
 * click — this channel's whole proposition is that the sponsored thread
 * touched their real repo.
 */
describe('pr_url is https-only before it becomes a destination', () => {
  // Shared with the other two surfaces' render suites, so none of them can
  // quietly test a shorter list than this one does.
  for (const state of ['landed', 'merged'] as const) {
    for (const pr_url of HOSTILE_PR_URLS) {
      test(`VM-15 ${state}: refuses ${JSON.stringify(pr_url)}`, () => {
        const model = view({ state, pr_url })
        expect(model.pullRequestHref).toBeNull()
        // Not just a null href: the action itself is off the menu, so a
        // surface cannot render a link with nowhere to go.
        expect(sponsoredProposalAction(model, 'open-pull-request')).toBeNull()
      })
    }

    // An unusable URL is the absent-field case, exactly like a missing
    // `branch` — the user still learns a sponsored thread reached their repo.
    test(`VM-16 ${state}: a refused link does not cost the rest of the card`, () => {
      const model = view({ state, pr_url: 'javascript:alert(1)' })
      expect(model.title).toBe(SPONSORED_STATE_TITLE[state])
      expect(model.actions.map((action) => action.kind)).toContain('dismiss')
    })

    test(`VM-17 ${state}: passes an https pull request through`, () => {
      expect(
        view({ state, pr_url: 'https://github.com/x/y/pull/7' })
          .pullRequestHref,
      ).toBe('https://github.com/x/y/pull/7')
    })
  }
})

/**
 * A logo token is minted per upload, so a re-upload kills the previous one.
 * Absent, stale and malformed are all ordinary, and none of them may become a
 * request or a path segment.
 */
describe('advertiser logo', () => {
  const TOKEN = VALID_LOGO_TOKEN

  test('VM-18 a well-formed token becomes the creative-image route', () => {
    const model = view({ advertiser_logo_token: TOKEN })
    expect(model.logoToken).toBe(TOKEN)
    expect(model.logoSrc).toBe(`/api/ads/first-party/creative-image/${TOKEN}`)
  })

  test('VM-19 no token is the ordinary no-logo case', () => {
    expect(view({}).logoToken).toBeNull()
    expect(view({}).logoSrc).toBeNull()
  })

  for (const token of MALFORMED_LOGO_TOKENS) {
    test(`VM-20 never mints a request for ${JSON.stringify(token)}`, () => {
      const model = view({ advertiser_logo_token: token })
      expect(model.logoToken).toBeNull()
      expect(model.logoSrc).toBeNull()
    })
  }
})

describe('copy fallbacks', () => {
  test('VM-21 why_this falls back to the channel promise', () => {
    expect(view({}).whyThis).toContain(
      'never read your code without your go-ahead',
    )
    expect(view({ why_this: 'You use Vercel.' }).whyThis).toBe(
      'You use Vercel.',
    )
  })

  test('VM-22 a failed run promises nothing changed even with no reason', () => {
    expect(view({ state: 'failed' }).failureReason).toContain(
      'Nothing was changed in your project',
    )
    expect(
      view({ state: 'failed', failure_reason: 'Budget exceeded' })
        .failureReason,
    ).toBe('Budget exceeded')
  })

  // A run old enough to predate the reconciler recording a branch still has to
  // render, and must not invent a branch name it cannot prove.
  test('VM-23 an absent branch is null rather than a guess', () => {
    expect(view({ state: 'committed' }).branch).toBeNull()
    expect(view({ state: 'committed', branch: '' }).branch).toBeNull()
    expect(view({ state: 'committed', branch: 'sponsored/acme' }).branch).toBe(
      'sponsored/acme',
    )
  })
})

describe('sponsoredProposalMenu', () => {
  test('VM-24 lists every channel control, in order', () => {
    expect(sponsoredProposalMenu('Acme Deploys')).toEqual([
      { key: 'why', label: 'Why this?' },
      { key: 'never-advertiser', label: 'Never show Acme Deploys' },
      { key: 'report', label: 'Report this proposal' },
      {
        key: 'opt-out',
        label: 'Turn off sponsored proposals',
        separatorBefore: true,
      },
    ])
  })
})

/**
 * The Accept in the overflow menu (COD-339).
 *
 * A surface with no room for a primary needs somewhere to put the answer to the
 * offer, and the only honest place is the top of the list of answers. It is
 * passed in rather than derived from the row, so a surface that cannot RUN a
 * sponsored task (Windows, per COD-336 item 3) simply does not offer it instead
 * of drawing a control that refuses.
 */
describe('sponsoredProposalMenu and the optional Accept', () => {
  test('VM-25 is unchanged when no accept label is given', () => {
    const menu = sponsoredProposalMenu('Acme')
    expect(menu.map((item) => item.key)).toEqual([
      'why',
      'never-advertiser',
      'report',
      'opt-out',
    ])
  })

  test('VM-26 puts the Accept first, and changes nothing else', () => {
    const menu = sponsoredProposalMenu('Acme', {
      acceptLabel: 'Set it up for me',
    })
    expect(menu[0]).toMatchObject({
      key: 'accept',
      label: 'Set it up for me',
    })
    expect(menu.slice(1)).toEqual(sponsoredProposalMenu('Acme'))
  })

  test('VM-27 an empty label is not an Accept', () => {
    // The label comes from the view model's action, which is absent in every
    // state but `offered`. An empty string reaching here must not draw a
    // nameless control.
    expect(
      sponsoredProposalMenu('Acme', { acceptLabel: '' }).map((i) => i.key),
    ).not.toContain('accept')
  })

  test('VM-28 the standing controls are still the last three, in order', () => {
    // Report, never-this-advertiser and the channel opt-out are the only
    // controls the user has over this channel. Adding an Accept above them must
    // not thin them out.
    const menu = sponsoredProposalMenu('Acme', { acceptLabel: 'Start' })
    expect(menu.slice(-3).map((item) => item.key)).toEqual([
      'never-advertiser',
      'report',
      'opt-out',
    ])
  })
})

describe('the advertiser CTA (COD-512)', () => {
  const CTA = FIXTURE_ADVERTISER_CTA_URL

  test('VM-29 committed, landed and merged offer the CTA under a neutral label carrying the advertiser name', () => {
    for (const state of ['committed', 'landed', 'merged'] as const) {
      const v = view({ state, advertiser_cta_url: CTA })
      expect(v.advertiserCtaHref).toBe(CTA)
      const action = sponsoredProposalAction(v, 'open-advertiser')
      expect(action).toEqual({
        kind: 'open-advertiser',
        label: 'Set up Acme Deploys',
        href: CTA,
      })
      // Never the lead answer: the PR decision and the PR link keep primacy.
      expect(action!.primary).toBeUndefined()
    }
  })

  test('VM-30 no state before a diff exists offers it, and failed never does', () => {
    for (const state of ['offered', 'accepted', 'running', 'failed'] as const) {
      const v = view({ state, advertiser_cta_url: CTA })
      expect(v.advertiserCtaHref).toBeNull()
      expect(kinds({ state, advertiser_cta_url: CTA })).not.toContain(
        'open-advertiser',
      )
    }
  })

  test('VM-31 an absent CTA is absent: no action, no placeholder, and the card is otherwise unchanged', () => {
    for (const state of ['committed', 'landed', 'merged'] as const) {
      const without = view({ state, pr_url: FIXTURE_PR_URL })
      const withCta = view({
        state,
        pr_url: FIXTURE_PR_URL,
        advertiser_cta_url: CTA,
      })
      expect(without.advertiserCtaHref).toBeNull()
      expect(kinds({ state })).not.toContain('open-advertiser')
      expect(
        withCta.actions.filter((a) => a.kind !== 'open-advertiser'),
      ).toEqual(without.actions)
    }
  })

  for (const advertiser_cta_url of HOSTILE_PR_URLS) {
    test(`VM-32 refuses ${JSON.stringify(advertiser_cta_url)} before it becomes a destination`, () => {
      const v = view({ state: 'committed', advertiser_cta_url })
      expect(v.advertiserCtaHref).toBeNull()
      expect(sponsoredProposalAction(v, 'open-advertiser')).toBeNull()
      // A refused link does not cost the rest of the card.
      expect(v.title).toBe(SPONSORED_STATE_TITLE.committed)
      expect(kinds({ state: 'committed', advertiser_cta_url })).toContain(
        'create-pull-request',
      )
    })
  }
})

// COD-665: the X on an accepted card hides it without touching the run, and a
// live run is minimized rather than concealed.
describe('sponsoredProposalMinimized', () => {
  test('VM-40 only a hidden card with a run in flight is drawn minimized', () => {
    for (const state of ['accepted', 'running'] as const) {
      expect(sponsoredProposalMinimized(row({ state, hidden: true }))).toBe(
        true,
      )
    }
    // An unhidden card never is.
    for (const state of ALL_STATES) {
      expect(sponsoredProposalMinimized(row({ state }))).toBe(false)
    }
    // A hidden card whose run ended is drawn in full, not guessed at: the
    // server stops returning it, so this is only ever a stale row.
    for (const state of [
      'offered',
      'committed',
      'delivered',
      'landed',
      'failed',
      'merged',
    ] as const) {
      expect(sponsoredProposalMinimized(row({ state, hidden: true }))).toBe(
        false,
      )
    }
  })
})

// COD-824: the plan rides the offer row and the pill follows the run from
// Accept onwards. The offer card itself no longer summarises the plan.
describe('offer plan and progress pill', () => {
  const PLAN = {
    step_count: 6,
    needs_user: ['Archil account'],
    estimate_seconds: 240,
  }

  test('VM-41 an offered card with a plan keeps the plan for the pill and says nothing of it', () => {
    const v = view({ state: 'offered', offer_plan: PLAN })
    expect(v.offerPlan).toEqual({
      stepCount: 6,
      needsUser: ['Archil account'],
      estimateSeconds: 240,
    })
    expect('offerSummary' in v).toBe(false)
    for (const field of [v.headline, v.body]) {
      expect(field).not.toContain('needs you')
    }
  })

  test('VM-42 no plan, or a malformed one, leaves the card as it was', () => {
    expect(view({ state: 'offered' }).offerPlan).toBeNull()
    for (const offer_plan of [
      { ...PLAN, step_count: -1 },
      { ...PLAN, step_count: 2.5 },
      { ...PLAN, needs_user: ['\u001b[31mred'] },
      { ...PLAN, needs_user: 'Archil account' },
      { ...PLAN, estimate_seconds: '240' },
    ]) {
      const v = view({
        state: 'offered',
        offer_plan: offer_plan as unknown as SponsoredProposalRow['offer_plan'],
      })
      expect(v.offerPlan).toBeNull()
    }
  })

  test('VM-43 the pill reads queued, running, needs you and done from Accept onwards', () => {
    const plan = view({ state: 'offered', offer_plan: PLAN }).offerPlan
    const steps = [
      { text: 'a', state: 'done' as const },
      { text: 'b', state: 'done' as const },
      { text: 'c', state: 'done' as const },
      { text: 'd', state: 'active' as const },
      { text: 'e', state: 'pending' as const },
      { text: 'f', state: 'pending' as const },
    ]
    expect(sponsoredProgressPill({ state: 'accepted', steps: [], plan })).toBe(
      '0/6 · Starting',
    )
    expect(
      sponsoredProgressPill({
        state: 'running',
        steps,
        plan,
        elapsedMs: 125_000,
      }),
    ).toBe('3/6 · 2m')
    expect(
      sponsoredProgressPill({
        state: 'accepted',
        steps: [],
        plan,
        needsYou: true,
      }),
    ).toBe('Needs you')
    for (const state of ['committed', 'delivered', 'landed', 'merged'] as const)
      expect(sponsoredProgressPill({ state, steps: [], plan })).toBe('6/6 ✓')
    // The offer and a failure have their own copy and no pill.
    expect(sponsoredProgressPill({ state: 'offered', steps, plan })).toBeNull()
    expect(sponsoredProgressPill({ state: 'failed', steps, plan })).toBeNull()
    // No plan and no steps still says something true.
    expect(
      sponsoredProgressPill({ state: 'accepted', steps: [], plan: null }),
    ).toBe('Starting')
    expect(
      sponsoredProgressPill({ state: 'delivered', steps: [], plan: null }),
    ).toBe('Done ✓')
  })
})

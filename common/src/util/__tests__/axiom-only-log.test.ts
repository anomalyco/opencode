import { describe, expect, test } from 'bun:test'

import {
  ADS_FETCH_COMPLETED_EVENT,
  ADS_FETCH_COMPLETED_FIELD_NAMES,
  ADS_FIRST_PARTY_DECISION_EVENT,
  ADS_FIRST_PARTY_CLICK_RECORDED_EVENT,
  ADS_FIRST_PARTY_IMPRESSION_RECORDED_EVENT,
  ADS_FIRST_PARTY_SETTLEMENT_EVENT,
  ADS_FIRST_PARTY_VIEW_ACK_EVENT,
  ADS_EXTERNAL_CONVERSION_CLICK_ID_SHAPES,
  ADS_EXTERNAL_CONVERSION_SELECTED_RAILS,
  ADS_EXTERNAL_CONVERSION_POSTBACK_EVENT,
  ADS_CAMPAIGN_INGRESS_EVIDENCE_EVENT,
  ADS_ADVERTISER_REPORTING_READ_EVENT,
  ADS_MCP_TOOL_CALL_EVENT,
  AD_CLICK_IVT_SCORED_EVENT,
  PAID_API_REQUEST_EVENT,
  ADS_SHOWCASE_PRESENTED_EVENT,
  CONTEXT_PRUNING_COMPLETED_EVENT,
  getAxiomOnlyLogEvent,
  STREAM_RECOVERY_EVENT,
  TOOL_CALL_REPAIR_EVENT,
  MECHANICAL_COMPACTION_SKIPPED_EVENT,
  CONTEXT_COMPACTION_COMPLETED_EVENT,
  COMPACTION_FIRST_OUTPUT_EVENT,
  COMPACTION_FOLLOWUP_EVENT,
  FILE_EDIT_LOOP_EVENT,
  TODO_PROGRESS_REMINDER_EVENT,
  ADS_CLIENT_EVENT_HYGIENE_FIELDS,
  ADS_FIRST_PARTY_TRACKING_FIELD_NAMES,
  FIRST_PARTY_VIEW_ACK_FIELD_NAMES,
} from '../axiom-only-log'

test('ships measured ad prediction latency and keeps absent timing absent', () => {
  expect(
    getAxiomOnlyLogEvent({
      axiomEvent: ADS_FETCH_COMPLETED_EVENT,
      ad_score_prediction_ms: 19.457,
    })?.data.ad_score_prediction_ms,
  ).toBe(19.457)
  expect(
    getAxiomOnlyLogEvent({
      axiomEvent: ADS_FETCH_COMPLETED_EVENT,
      outcome: 'fill',
    })?.data,
  ).not.toHaveProperty('ad_score_prediction_ms')
})

describe('getAxiomOnlyLogEvent', () => {
  test('ships click quality facts with explicit unknowns and bounded reasons', () => {
    const features = {
      impressionId: 'impression-a',
      advertiserId: 'advertiser-a',
      verdict: 'suspect',
      ivtVersion: 'v1',
      reasons: ['view_pending', 'traffic_class_unknown'],
      settlementStatus: 'charged',
      settlementReason: null,
      chargedCents: 150,
      servedToClickMs: 1200,
      viewToClickMs: null,
      viewState: 'missing',
      prefetchAvailable: true,
      accountBanned: false,
      bannedIdentityMatch: null,
      thirdPartyClient: false,
      hourOfDayPacific: 15,
      accountAgeDays: 30,
      trustLevel: 'trusted',
      hasPaid: false,
      emailVerified: true,
      privacyFlagged: false,
      privacyCorroborated: null,
      emailDomainClass: 'ordinary',
      asn: 123,
      hosting: false,
      anonymizing: null,
      clickCountry: 'US',
      signupCountry: 'US',
      countryMatchesSignup: true,
      deviceKind: 'cli',
      deviceAccountsClickingCampaignToday: 1,
      userPaidClicksToday: 2,
      campaignId: 'campaign-a',
      placementId: null,
      surface: 'cli',
      clientSurface: 'cli_api',
      trafficClass: 'unknown',
    }
    const event = getAxiomOnlyLogEvent({
      axiomEvent: AD_CLICK_IVT_SCORED_EVENT,
      ...features,
      userId: 'private-user',
      user_id: 'private-user',
      clientIp: '192.0.2.1',
      deviceKey: 'cli:private-device',
      ipPrefixHash: 'private-hash',
      request: { token: 'secret' },
    })
    expect(event).toEqual({ event: AD_CLICK_IVT_SCORED_EVENT, data: features })
    // Rechecking the wire row at the sink must retain the same feature shape.
    expect(getAxiomOnlyLogEvent(event?.data, event?.event)).toEqual(event)
  })

  test('drops malformed click quality fields and unbounded reason payloads', () => {
    for (const reasons of [
      ['view_pending', { private: 'content' }],
      ['private content with spaces'],
      ['a'.repeat(65)],
      Array(33).fill('view_pending'),
      'view_pending',
    ]) {
      expect(
        getAxiomOnlyLogEvent({
          axiomEvent: AD_CLICK_IVT_SCORED_EVENT,
          reasons,
          servedToClickMs: Number.POSITIVE_INFINITY,
          hasPaid: 'false',
          trustLevel: 1,
          campaignId: { secret: 'private' },
          unknown: null,
        }),
      ).toEqual({ event: AD_CLICK_IVT_SCORED_EVENT, data: {} })
    }
  })

  test('preserves the optional validated browser inline cadence on completion', () => {
    const cadence = 'one_per_reply_90s_v1'
    expect(ADS_FETCH_COMPLETED_FIELD_NAMES).toContain('client_inline_cadence')
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_FETCH_COMPLETED_EVENT,
        client_inline_cadence: cadence,
        private_input: 'never shipped',
      }),
    ).toEqual({
      event: ADS_FETCH_COMPLETED_EVENT,
      data: { client_inline_cadence: cadence },
    })
  })

  test('ships the new-user ad ramp fields with their types', () => {
    const fields = {
      new_user_ramp_outcome: 'decided',
      session_index: 2,
      new_user_ramp_suppressed: true,
      new_user_ramp_keep_bps: 3333,
      new_user_signup_day: '2026-10-21',
      no_fill_reason: 'new_user_ramp',
    }
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_FETCH_COMPLETED_EVENT,
        ...fields,
        user_created_at: '2026-10-21T00:00:00Z',
      }),
    ).toEqual({ event: ADS_FETCH_COMPLETED_EVENT, data: fields })
    // A wrong type is dropped, not coerced.
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_FETCH_COMPLETED_EVENT,
        session_index: '2',
        new_user_ramp_suppressed: 'yes',
      })?.data,
    ).toEqual({})
  })

  test('strictly bounds client-reported Showcase presentation telemetry', () => {
    const valid = {
      axiomEvent: ADS_SHOWCASE_PRESENTED_EVENT,
      gravity_showcase_version: 'gravity-showcase-v1',
      gravity_showcase_config_id: 'gsc_abc123',
      gravity_showcase_arm: 'treatment',
      gravity_showcase_attempt_id: '5b32fd40-758b-4d10-8ce5-9fd098299453',
      gravity_showcase_opportunity_id: 'opp_0123456789abcdef0123456789abcdef',
      gravity_showcase_variant: 'curated',
      placement_id: 'Desktop-Showcase',
      surface: 'cli_chat',
      format: 'showcase',
      client_event_id: '6b32fd40-758b-4d10-8ce5-9fd098299453',
      client_family: 'desktop',
      token: 'private-token',
    }
    const result = getAxiomOnlyLogEvent(valid)
    expect(result?.event).toBe(ADS_SHOWCASE_PRESENTED_EVENT)
    expect(result?.data).not.toHaveProperty('token')
    expect(result?.data).toMatchObject({
      gravity_showcase_attempt_id: valid.gravity_showcase_attempt_id,
      gravity_showcase_variant: 'curated',
      placement_id: 'Desktop-Showcase',
      format: 'showcase',
    })
    for (const invalid of [
      { ...valid, gravity_showcase_arm: 'other' },
      { ...valid, gravity_showcase_attempt_id: 'not-a-uuid' },
      { ...valid, gravity_showcase_opportunity_id: 'opp_private' },
      { ...valid, placement_id: 'Desktop-Below-Chat' },
      { ...valid, client_family: 'web' },
    ])
      expect(getAxiomOnlyLogEvent(invalid)).toEqual({
        event: ADS_SHOWCASE_PRESENTED_EVENT,
        data: {},
      })
  })
  test('keeps a content-free MCP census and drops arguments, results and secrets', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_MCP_TOOL_CALL_EVENT,
        advertiser_id: 'advertiser-a',
        key_id: 'key-a',
        tool: 'get_account',
        outcome: 'ok',
        duration_ms: 12,
        arguments: { campaign: 'private-input' },
        result: { profile: 'private-output' },
        authorization: 'Bearer must-not-leak',
        error: { message: 'private' },
      }),
    ).toEqual({
      event: ADS_MCP_TOOL_CALL_EVENT,
      data: {
        advertiser_id: 'advertiser-a',
        key_id: 'key-a',
        tool: 'get_account',
        outcome: 'ok',
        duration_ms: 12,
      },
    })
  })
  test('keeps the paid API request census and drops content and secrets', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: PAID_API_REQUEST_EVENT,
        request_id: 'request-1',
        api_key_id: 'key-1',
        account_id: 'account-1',
        model: 'deepseek-v4-flash',
        provider: 'deepseek',
        outcome: 'success',
        http_status: 200,
        billing_state: 'settled',
        attempts: 1,
        stream: true,
        input_tokens: 10,
        cached_input_tokens: 4,
        output_tokens: 5,
        reasoning_tokens: 0,
        upstream_cost_micros: 17,
        charged_micros: 19,
        latency_ms: 250,
        ttft_ms: 90,
        authorization: 'Bearer fb_live_secret',
        messages: [{ role: 'user', content: 'private prompt' }],
        userId: 'user-1',
        charged_usd: '0.000019',
      }),
    ).toEqual({
      event: PAID_API_REQUEST_EVENT,
      data: {
        request_id: 'request-1',
        api_key_id: 'key-1',
        account_id: 'account-1',
        model: 'deepseek-v4-flash',
        provider: 'deepseek',
        outcome: 'success',
        http_status: 200,
        billing_state: 'settled',
        attempts: 1,
        stream: true,
        input_tokens: 10,
        cached_input_tokens: 4,
        output_tokens: 5,
        reasoning_tokens: 0,
        upstream_cost_micros: 17,
        charged_micros: 19,
        latency_ms: 250,
        ttft_ms: 90,
      },
    })
  })
  test('keeps only the advertiser reporting audit contract', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_ADVERTISER_REPORTING_READ_EVENT,
        advertiser_id: 'advertiser-a',
        key_id: 'key-a',
        endpoint: 'delivery',
        range_days: 30,
        rows: 12,
        duration_ms: 42,
        outcome: 'ok',
        authorization: 'Bearer must-not-leak',
      }),
    ).toEqual({
      event: ADS_ADVERTISER_REPORTING_READ_EVENT,
      data: {
        advertiser_id: 'advertiser-a',
        key_id: 'key-a',
        endpoint: 'delivery',
        range_days: 30,
        rows: 12,
        duration_ms: 42,
        outcome: 'ok',
      },
    })
  })

  test('sanitizes context-pruning metadata', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: CONTEXT_PRUNING_COMPLETED_EVENT,
        trigger_reason: 'context_limit',
        client_session_id: 'turn-123',
        dropped_user_entry_count: 2,
        live_user_prompt_text_preserved: true,
        prompt: 'must not leave the client',
        nested: { secret: true },
        context_token_count: Number.POSITIVE_INFINITY,
      }),
    ).toEqual({
      event: CONTEXT_PRUNING_COMPLETED_EVENT,
      data: {
        trigger_reason: 'context_limit',
        client_session_id: 'turn-123',
        dropped_user_entry_count: 2,
        live_user_prompt_text_preserved: true,
      },
    })
  })

  test('does not treat arbitrary events as Axiom-only', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: 'untrusted.event',
        prompt: 'secret',
      }),
    ).toBeNull()
  })

  test('does not treat an Object.prototype property name as a registered event', () => {
    // The event name is caller-supplied (any logger.*(data, msg) call sets
    // `data.axiomEvent`). Guards against ever matching it with a lookup keyed
    // on that name (e.g. a plain-object registry), where 'constructor' would
    // resolve through the prototype chain and get treated as registered —
    // shipping `{}` in place of the log's real payload. Must be rejected like
    // any other unknown event, via both the data-field and event-param path.
    for (const poisonEvent of [
      'constructor',
      'toString',
      'hasOwnProperty',
      'valueOf',
      '__proto__',
    ]) {
      expect(
        getAxiomOnlyLogEvent({
          axiomEvent: poisonEvent,
          prompt: 'must not be silently dropped',
        }),
      ).toBeNull()
      expect(
        getAxiomOnlyLogEvent(
          { prompt: 'must not be silently dropped' },
          poisonEvent,
        ),
      ).toBeNull()
    }
  })

  test('sanitizes the client wire format identified by its top-level event', () => {
    expect(
      getAxiomOnlyLogEvent(
        {
          dropped_user_entry_count: 2,
          prompt: 'must not reach Axiom',
        },
        CONTEXT_PRUNING_COMPLETED_EVENT,
      ),
    ).toEqual({
      event: CONTEXT_PRUNING_COMPLETED_EVENT,
      data: { dropped_user_entry_count: 2 },
    })
  })

  test('accepts an allowlisted top-level event with empty data', () => {
    expect(getAxiomOnlyLogEvent(null, CONTEXT_PRUNING_COMPLETED_EVENT)).toEqual(
      {
        event: CONTEXT_PRUNING_COMPLETED_EVENT,
        data: {},
      },
    )
  })

  test('sanitizes stream-recovery metadata', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: STREAM_RECOVERY_EVENT,
        metric: 'stream_recovery_detected',
        source: 'stream-interrupted',
        model: 'openrouter/anthropic/claude-sonnet-4.5',
        agentId: 'base2',
        runId: 'run-123',
        userInputId: 'input-456',
        finishReason: 'unknown',
        hasYieldedContent: true,
        consecutive: 2,
        // Not in the allowlist: must not leak through.
        userId: 'user-789',
        message: 'must not leave the client',
        messageHistory: [{ role: 'user', content: 'secret' }],
      }),
    ).toEqual({
      event: STREAM_RECOVERY_EVENT,
      data: {
        metric: 'stream_recovery_detected',
        source: 'stream-interrupted',
        model: 'openrouter/anthropic/claude-sonnet-4.5',
        agentId: 'base2',
        runId: 'run-123',
        userInputId: 'input-456',
        finishReason: 'unknown',
        hasYieldedContent: true,
        consecutive: 2,
      },
    })
  })

  test('a tool-call repair ships names only, never the arguments', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: TOOL_CALL_REPAIR_EVENT,
        metric: 'arguments_repaired',
        toolName: 'str_replace',
        repair: 'unescaped-quote',
        model: 'deepseek/deepseek-v4-flash',
        input: '{"path": "secret.ts"}',
      }),
    ).toEqual({
      event: TOOL_CALL_REPAIR_EVENT,
      data: {
        metric: 'arguments_repaired',
        toolName: 'str_replace',
        repair: 'unescaped-quote',
        model: 'deepseek/deepseek-v4-flash',
      },
    })
  })

  test('a skipped compaction ships a fixed error kind, never the message', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: MECHANICAL_COMPACTION_SKIPPED_EVENT,
        agent_run_id: 'run-1',
        model: 'deepseek/deepseek-v4-flash',
        trigger_reason: 'context_limit',
        error_kind: 'over_budget',
        error_name: 'Error',
        context_token_count: 40_000,
        max_context_length: 32_768,
        // Not in the allowlist: may quote the request.
        error: 'The current request and agent instructions exceed ...',
      }),
    ).toEqual({
      event: MECHANICAL_COMPACTION_SKIPPED_EVENT,
      data: {
        agent_run_id: 'run-1',
        model: 'deepseek/deepseek-v4-flash',
        trigger_reason: 'context_limit',
        error_kind: 'over_budget',
        error_name: 'Error',
        context_token_count: 40_000,
        max_context_length: 32_768,
      },
    })
  })

  test('mechanical compaction ships its sizes and counts', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: CONTEXT_COMPACTION_COMPLETED_EVENT,
        agent_run_id: 'run-1',
        trigger_reason: 'cache_expiry',
        context_token_count: 212_000,
        summary_estimated_tokens: 13_000,
        preserved_fresh_messages: 2,
        working_set_files: 3,
        working_set_stubs: 9,
        post_tokens: 41_000,
        // Not in the allowlist: user content.
        summaryText: '[USER]\nsecret',
      }),
    ).toEqual({
      event: CONTEXT_COMPACTION_COMPLETED_EVENT,
      data: {
        agent_run_id: 'run-1',
        trigger_reason: 'cache_expiry',
        context_token_count: 212_000,
        summary_estimated_tokens: 13_000,
        preserved_fresh_messages: 2,
        working_set_files: 3,
        working_set_stubs: 9,
        post_tokens: 41_000,
      },
    })
  })

  test('a continuation run is marked on its first output and compactions', () => {
    for (const axiomEvent of [
      COMPACTION_FIRST_OUTPUT_EVENT,
      CONTEXT_COMPACTION_COMPLETED_EVENT,
    ]) {
      expect(
        getAxiomOnlyLogEvent({
          axiomEvent,
          agent_run_id: 'run-1',
          continuation_prompt: 'true',
        })?.data,
      ).toMatchObject({ agent_run_id: 'run-1', continuation_prompt: 'true' })
    }
  })

  test('compaction follow-up ships counts, never a path', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: COMPACTION_FOLLOWUP_EVENT,
        agent_run_id: 'run-1',
        trigger_reason: 'context_limit',
        ended_by: 'compaction',
        elided_read_paths: 12,
        reread_paths: 4,
        read_tokens_after: 90_000,
        // Not in the allowlist.
        elidedPaths: ['src/secret.ts'],
        userId: 'user-1',
      }),
    ).toEqual({
      event: COMPACTION_FOLLOWUP_EVENT,
      data: {
        agent_run_id: 'run-1',
        trigger_reason: 'context_limit',
        ended_by: 'compaction',
        elided_read_paths: 12,
        reread_paths: 4,
        read_tokens_after: 90_000,
      },
    })
  })

  test('file-edit loop ships counts and flags, never a path or an edit', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: FILE_EDIT_LOOP_EVENT,
        metric: 'file_edit_loop_same_file',
        consecutive: 3,
        strictConsecutive: 1,
        guardEligible: true,
        varied: true,
        interleaved: false,
        mixedStep: false,
        toolName: 'str_replace',
        model: 'upstage/solar-pro-4',
        agentId: 'base3',
        runId: 'run-1',
        // Not in the allowlist.
        path: 'src/engine.js',
        oldString: 'const secret = 1',
        userId: 'user-1',
      }),
    ).toEqual({
      event: FILE_EDIT_LOOP_EVENT,
      data: {
        metric: 'file_edit_loop_same_file',
        consecutive: 3,
        strictConsecutive: 1,
        guardEligible: true,
        varied: true,
        interleaved: false,
        mixedStep: false,
        toolName: 'str_replace',
        model: 'upstage/solar-pro-4',
        agentId: 'base3',
        runId: 'run-1',
      },
    })
  })

  test('to-do progress reminder ships counts, never the to-dos or the user', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: TODO_PROGRESS_REMINDER_EVENT,
        done: 1,
        total: 5,
        callsSinceUpdate: 8,
        model: 'z-ai/glm-5.3-flash',
        agentId: 'base3',
        runId: 'run-1',
        // Not in the allowlist.
        userId: 'user-1',
        todos: ['Fix the secret thing'],
      }),
    ).toEqual({
      event: TODO_PROGRESS_REMINDER_EVENT,
      data: {
        done: 1,
        total: 5,
        callsSinceUpdate: 8,
        model: 'z-ai/glm-5.3-flash',
        agentId: 'base3',
        runId: 'run-1',
      },
    })
  })

  test('drops a stream-recovery field with the wrong value type', () => {
    // consecutive must be a number; a string value for it (or any other
    // type mismatch) is dropped rather than coerced.
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: STREAM_RECOVERY_EVENT,
        metric: 'stream_recovery_rescued',
        consecutive: '2',
      }),
    ).toEqual({
      event: STREAM_RECOVERY_EVENT,
      data: { metric: 'stream_recovery_rescued' },
    })
  })

  test('preserves bounded scalar ad-routing metadata and drops identifiers', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_FETCH_COMPLETED_EVENT,
        outcome: 'fill',
        opportunity_id: 'opp_11111111-2222-3333-4444-555555555555',
        policy_version: 'a1b2c3d4e5f6',
        policy_commit: 'deadbeefcafe',
        sample_rate: 1,
        eligible_campaign_count: 2,
        excluded_campaign_count: 3,
        eligible_campaign_labels: 'coderabbit,pilot-b',
        exclusion_reasons: 'daily_cap_spent:1,tag_mismatch:2',
        hour_utc: 14,
        session_ad_seq: 3,
        model: 'deepseek-v4-flash',
        slot_erpm_bucket: 'unscored',
        first_party_geo_multiplier_bps: 6_500,
        first_party_geo_cpc_bucket: '25_to_lt_50',
        first_party_geo_cpc_version: 'geo-v-applied',
        first_party_geo_shadow_version: 'geo-v-candidate',
        first_party_geo_shadow_multiplier_bps: 5_000,
        first_party_geo_shadow_cpc_bucket: '25_to_lt_50',
        requested_provider: 'gravity',
        served_provider: 'first_party',
        attempted_provider_chain: 'gravity>first_party',
        experiment_arm: 'treatment',
        first_party_route: 'gravity_then_first_party',
        first_party_backfill_enabled: true,
        first_party_geo_routing_enabled: true,
        first_party_inventory_geo_tier: 'tier1',
        first_party_geo_source: 'cloudflare',
        first_party_country_code: 'US',
        first_party_billing_mode: 'cpc',
        first_party_served_cohort: 'pilot-a',
        first_party_entrypoint: 'primary',
        first_party_geo_tier: 'full',
        first_party_geo_floored: false,
        geo_cpc_enabled: true,
        gravity_outcome: 'no_fill',
        selection_reason: 'gravity_no_fill_backfill',
        ad_count: 1,
        surface: 'cli',
        placement_id: 'CLI-Chat-Inline',
        duration_ms: 42,
        client_ua_product: 'freebuff-cli',
        client_ua_version: '1.2.3',
        yield_actual_attempt_chain: 'gravity>first_party',
        // Arrays must be producer-encoded as attempted_provider_chain.
        attempted_providers: ['gravity', 'first_party'],
        // High-cardinality identifiers and content do not reach Axiom.
        userId: 'user-123',
        advertiser_id: 'advertiser-123',
        chat_session_id: 'session-123',
        campaign_ids: ['campaign-123'],
        creative_ids: ['creative-123'],
        ad_url: 'https://example.com/secret',
        yield_shadow_raw_ecpm_cents: 123.45,
        yield_shadow_provider_priors: { gravity: 0.12 },
        yield_shadow_provider_outcomes: ['fill'],
        yield_shadow_campaign_id: 'campaign-123',
        yield_shadow_creative_url: 'https://example.com/creative',
        yield_shadow_error: 'upstream timeout',
        messages: [{ role: 'user', content: 'secret' }],
      }),
    ).toEqual({
      event: ADS_FETCH_COMPLETED_EVENT,
      data: {
        outcome: 'fill',
        opportunity_id: 'opp_11111111-2222-3333-4444-555555555555',
        policy_version: 'a1b2c3d4e5f6',
        policy_commit: 'deadbeefcafe',
        sample_rate: 1,
        eligible_campaign_count: 2,
        excluded_campaign_count: 3,
        eligible_campaign_labels: 'coderabbit,pilot-b',
        exclusion_reasons: 'daily_cap_spent:1,tag_mismatch:2',
        hour_utc: 14,
        session_ad_seq: 3,
        model: 'deepseek-v4-flash',
        slot_erpm_bucket: 'unscored',
        first_party_geo_multiplier_bps: 6_500,
        first_party_geo_cpc_bucket: '25_to_lt_50',
        first_party_geo_cpc_version: 'geo-v-applied',
        first_party_geo_shadow_version: 'geo-v-candidate',
        first_party_geo_shadow_multiplier_bps: 5_000,
        first_party_geo_shadow_cpc_bucket: '25_to_lt_50',
        requested_provider: 'gravity',
        served_provider: 'first_party',
        attempted_provider_chain: 'gravity>first_party',
        experiment_arm: 'treatment',
        first_party_route: 'gravity_then_first_party',
        first_party_backfill_enabled: true,
        first_party_geo_routing_enabled: true,
        first_party_inventory_geo_tier: 'tier1',
        first_party_geo_source: 'cloudflare',
        first_party_country_code: 'US',
        first_party_billing_mode: 'cpc',
        first_party_served_cohort: 'pilot-a',
        first_party_entrypoint: 'primary',
        first_party_geo_tier: 'full',
        first_party_geo_floored: false,
        geo_cpc_enabled: true,
        gravity_outcome: 'no_fill',
        selection_reason: 'gravity_no_fill_backfill',
        ad_count: 1,
        surface: 'cli',
        placement_id: 'CLI-Chat-Inline',
        duration_ms: 42,
        client_ua_product: 'freebuff-cli',
        client_ua_version: '1.2.3',
        yield_actual_attempt_chain: 'gravity>first_party',
      },
    })
  })

  test('names and sanitizes first-party selection telemetry', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_FIRST_PARTY_DECISION_EVENT,
        outcome: 'no_fill',
        no_fill_reason: 'no_eligible_campaign',
        primary_allocation_invalid: true,
        placement_count: 2,
        candidate_count: 4,
        candidate_load_ms: 8,
        frequency_status: 'unavailable',
        frequency_unavailable_cause: 'timeout',
        frequency_unavailable_causes: 'timeout,unreachable',
        frequency_reservation_ms: 75,
        frequency_max_reservation_ms: 75,
        duration_ms: 11,
        campaign_ids: ['campaign-123'],
        creative_ids: ['creative-123'],
        placement_ids: ['CLI-Chat-Inline'],
        userId: 'user-123',
        reasons: ['budget_exhausted'],
        nested: { private: true },
      }),
    ).toEqual({
      event: ADS_FIRST_PARTY_DECISION_EVENT,
      data: {
        outcome: 'no_fill',
        no_fill_reason: 'no_eligible_campaign',
        primary_allocation_invalid: true,
        placement_count: 2,
        candidate_count: 4,
        candidate_load_ms: 8,
        frequency_status: 'unavailable',
        frequency_unavailable_cause: 'timeout',
        frequency_unavailable_causes: 'timeout,unreachable',
        frequency_reservation_ms: 75,
        frequency_max_reservation_ms: 75,
        duration_ms: 11,
      },
    })
  })

  test('keeps the ranker counters and drops its campaign ids', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_FIRST_PARTY_DECISION_EVENT,
        outcome: 'fill',
        ranker_mode: 'shadow',
        ranker_version: 'l2v0_2026_09',
        ranker_evidence: 'ready',
        ranker_scored_placements: 2,
        ranker_disagreements: 1,
        ranker_lead_campaign_id: 'campaign-123',
        rankedLeadCampaignId: 'campaign-123',
      }),
    ).toEqual({
      event: ADS_FIRST_PARTY_DECISION_EVENT,
      data: {
        outcome: 'fill',
        ranker_mode: 'shadow',
        ranker_version: 'l2v0_2026_09',
        ranker_evidence: 'ready',
        ranker_scored_placements: 2,
        ranker_disagreements: 1,
      },
    })
  })

  test("keeps F's fatigue aggregates and drops anything per campaign or user", () => {
    const fatigue = {
      ranker_fatigue_status: 'ready',
      ranker_fatigue_read_ms: 3,
      ranker_fatigue_history_len: 17,
      ranker_fatigue_normalization: 'none',
      ranker_fatigue_fatigued_candidates: 2,
      ranker_fatigue_min_ppm: 400_000,
      ranker_fatigue_mean_ppm: 700_000,
      ranker_fatigue_disagreements: 1,
    }
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_FIRST_PARTY_DECISION_EVENT,
        outcome: 'fill',
        ranker_mode: 'shadow',
        ranker_version: 'l2v0f_2026_09',
        ...fatigue,
        ranker_fatigue_campaign_id: 'campaign-123',
        ranker_fatigue_user_id: 'user-123',
        exposureByCampaign: { 'campaign-123': 2.86 },
      }),
    ).toEqual({
      event: ADS_FIRST_PARTY_DECISION_EVENT,
      data: {
        outcome: 'fill',
        ranker_mode: 'shadow',
        ranker_version: 'l2v0f_2026_09',
        ...fatigue,
      },
    })
  })

  test('keeps the Flash pCTR attempt fields', () => {
    const flash = {
      decisions_pctr_model: 'perpetual_flash:pclick_v1',
      decisions_pctr_outcome: 'timeout',
      decisions_pctr_latency_ms: 401.2,
      decisions_pctr_questions: 12,
      decisions_pctr_eligible_ads: 40,
      decisions_pctr_estimated_input_tokens: 3200,
      decisions_pctr_input_tokens: 3150,
      decisions_pctr_context_trimmed: false,
      decisions_pctr_history_omitted: true,
      decisions_pctr_message_context: 'withheld',
    }
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_FIRST_PARTY_DECISION_EVENT,
        outcome: 'fill',
        ...flash,
        decisions_pctr_scores: { 'creative-123': 0.4 },
      }),
    ).toEqual({
      event: ADS_FIRST_PARTY_DECISION_EVENT,
      data: { outcome: 'fill', ...flash },
    })
  })

  test('keeps the COD-760 stage verdicts on fetch completion', () => {
    const verdicts = {
      no_fill_reason: 'direct_all_filtered',
      direct_result: 'all_filtered',
      house_result: 'user_subscribed',
    }
    const event = getAxiomOnlyLogEvent({
      axiomEvent: ADS_FETCH_COMPLETED_EVENT,
      outcome: 'no_fill',
      ...verdicts,
      // The training log carries the per-leg detail; it never rides here.
      candidate_legs: { gravity: { outcome: 'empty' } },
      // The pre-rename names shipped for ~2h and are no longer allowlisted.
      first_party_outcome: 'all_ineligible',
      house_outcome: 'subscriber',
    })
    expect(event?.data).toEqual({ outcome: 'no_fill', ...verdicts })
    expect(ADS_FETCH_COMPLETED_FIELD_NAMES).toEqual(
      expect.arrayContaining([
        'no_fill_reason',
        'direct_result',
        'house_result',
      ]),
    )
    expect(ADS_FETCH_COMPLETED_FIELD_NAMES).not.toContain('first_party_outcome')
    expect(ADS_FETCH_COMPLETED_FIELD_NAMES).not.toContain('house_outcome')
  })

  test('names and sanitizes first-party settlement telemetry', () => {
    expect(
      getAxiomOnlyLogEvent(
        {
          billing_model: 'cpc',
          settlement_status: 'charged',
          amount_cents: 75,
          balance_cents: 925,
          duration_ms: 6,
          userId: 'user-123',
          advertiser_id: 'advertiser-123',
          campaign_id: 'campaign-123',
          ad_impression_id: 'impression-123',
          error: { message: 'private failure detail' },
        },
        ADS_FIRST_PARTY_SETTLEMENT_EVENT,
      ),
    ).toEqual({
      event: ADS_FIRST_PARTY_SETTLEMENT_EVENT,
      data: {
        billing_model: 'cpc',
        settlement_status: 'charged',
        amount_cents: 75,
        balance_cents: 925,
        duration_ms: 6,
      },
    })
  })

  test('keeps first-party tracking telemetry content- and identity-free', () => {
    for (const event of [
      ADS_FIRST_PARTY_CLICK_RECORDED_EVENT,
      ADS_FIRST_PARTY_IMPRESSION_RECORDED_EVENT,
    ]) {
      expect(
        getAxiomOnlyLogEvent({
          axiomEvent: event,
          provider: 'first_party',
          surface: 'cli_chat',
          placement_id: 'CLI-Chat-Inline',
          already_clicked: false,
          pixel_count: 0,
          userId: 'user-private',
          ad_impression_id: 'impression-private',
          title: 'private creative',
          cta: 'private cta',
          ad_url: 'https://advertiser.example/private',
        }),
      ).toEqual({
        event,
        data: {
          provider: 'first_party',
          surface: 'cli_chat',
          placement_id: 'CLI-Chat-Inline',
          already_clicked: false,
          pixel_count: 0,
        },
      })
    }
  })

  test('accepts only the exact bounded first-party view acknowledgement schema', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_FIRST_PARTY_VIEW_ACK_EVENT,
        surface: 'waiting_room',
        placement_id: 'waiting-room-1',
        outcome: 'accepted',
        attempt: 1,
        duration_ms: 250,
        client_family: 'cli',
      }),
    ).toEqual({
      event: ADS_FIRST_PARTY_VIEW_ACK_EVENT,
      data: {
        surface: 'waiting_room',
        placement_id: 'waiting-room-1',
        outcome: 'accepted',
        attempt: 1,
        duration_ms: 250,
        client_family: 'cli',
      },
    })
  })

  // COD-365: released binaries send the six-field shape, newer ones add
  // `client_event_id` and `sample_rate`. Both must validate; a malformed
  // optional field rejects the whole event like a malformed required one.
  test('accepts the COD-365 optional view-ack fields and keeps the old shape valid', () => {
    const legacy = {
      surface: 'cli_chat',
      placement_id: 'CLI-Chat-Inline',
      outcome: 'accepted',
      attempt: 1,
      duration_ms: 12,
      client_family: 'cli',
    }
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_FIRST_PARTY_VIEW_ACK_EVENT,
        ...legacy,
      }),
    ).toEqual({ event: ADS_FIRST_PARTY_VIEW_ACK_EVENT, data: legacy })
    const modern = {
      ...legacy,
      client_event_id: '123e4567-e89b-42d3-a456-426614174000',
      sample_rate: 1,
    }
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_FIRST_PARTY_VIEW_ACK_EVENT,
        ...modern,
      }),
    ).toEqual({ event: ADS_FIRST_PARTY_VIEW_ACK_EVENT, data: modern })
    // COD-2257: hybrid Desktop renders the web surface, so the ack names
    // the serving app.
    for (const clientApp of ['desktop', 'web'] as const) {
      const tagged = { ...modern, client_app: clientApp }
      expect(
        getAxiomOnlyLogEvent({
          axiomEvent: ADS_FIRST_PARTY_VIEW_ACK_EVENT,
          ...tagged,
        }),
      ).toEqual({ event: ADS_FIRST_PARTY_VIEW_ACK_EVENT, data: tagged })
    }
    for (const payload of [
      { ...modern, client_event_id: 'not an id' },
      { ...modern, client_event_id: 'x'.repeat(129) },
      { ...modern, client_event_id: 42 },
      { ...modern, sample_rate: 0 },
      { ...modern, sample_rate: 1.5 },
      { ...modern, sample_rate: '1' },
      { ...modern, client_app: 'cli' },
      { ...modern, client_app: 42 },
    ]) {
      expect(
        getAxiomOnlyLogEvent({
          axiomEvent: ADS_FIRST_PARTY_VIEW_ACK_EVENT,
          ...payload,
        }),
      ).toBeNull()
    }
  })

  // COD-2257: the ads-performance board classifies platform by `client_app`
  // first, so hybrid Desktop's Web slots count as Desktop.
  test('keeps client_app on the completion and first-party tracking events', () => {
    for (const event of [
      ADS_FETCH_COMPLETED_EVENT,
      ADS_FIRST_PARTY_IMPRESSION_RECORDED_EVENT,
      ADS_FIRST_PARTY_CLICK_RECORDED_EVENT,
    ]) {
      expect(
        getAxiomOnlyLogEvent({
          axiomEvent: event,
          placement_id: 'Above-Input-Web',
          client_app: 'desktop',
        })?.data,
      ).toEqual({ placement_id: 'Above-Input-Web', client_app: 'desktop' })
      expect(
        getAxiomOnlyLogEvent({
          axiomEvent: event,
          placement_id: 'Above-Input-Web',
          client_app: null,
        })?.data,
      ).toEqual({ placement_id: 'Above-Input-Web' })
    }
  })

  test('carries the COD-365 hygiene fields on the tracking events', () => {
    for (const event of [
      ADS_FIRST_PARTY_IMPRESSION_RECORDED_EVENT,
      ADS_FIRST_PARTY_CLICK_RECORDED_EVENT,
    ]) {
      expect(
        getAxiomOnlyLogEvent({
          axiomEvent: event,
          provider: 'first_party',
          client_event_id: 'evt-1',
          deduped: false,
          render_delay_ms: 1234,
          opportunity_id: 'opp_1',
          creative_version: 2,
          client_family: 'desktop',
          sample_rate: 1,
          userId: 'user-private',
          view_event_id: 'private',
        }),
      ).toEqual({
        event,
        data: {
          provider: 'first_party',
          client_event_id: 'evt-1',
          deduped: false,
          render_delay_ms: 1234,
          opportunity_id: 'opp_1',
          creative_version: 2,
          client_family: 'desktop',
          sample_rate: 1,
        },
      })
    }
  })

  // AC6 (COD-365), scoped to the allowlists COD-365 owns: the CLIENT-emitted
  // ads events. `ADS_FETCH_COMPLETED_FIELDS` is a server event owned by the
  // rail slice (COD-369 / D1): it already carries `sample_rate`, and the day
  // it also carries `client_family` this guard should be widened to
  // `ADS_FETCH_COMPLETED_FIELD_NAMES` for both -- deliberately NOT asserted
  // here so this test cannot red that branch while the two land separately.
  test('CI guard: every client ads allowlist carries the hygiene fields', () => {
    for (const field of ADS_CLIENT_EVENT_HYGIENE_FIELDS) {
      expect(ADS_FIRST_PARTY_TRACKING_FIELD_NAMES).toContain(field)
      expect(FIRST_PARTY_VIEW_ACK_FIELD_NAMES).toContain(field)
    }
  })

  test('rejects malformed or private first-party view acknowledgement payloads', () => {
    const valid = {
      surface: 'cli_chat',
      placement_id: 'CLI-Chat-Inline',
      outcome: 'network_error',
      attempt: 3,
      duration_ms: 1,
      client_family: 'desktop',
    }
    const invalid = [
      { ...valid, impression_token: 'private-token' },
      { ...valid, error: { message: 'private raw error' } },
      { ...valid, url: 'https://private.example' },
      { ...valid, placement_id: 'unknown-slot' },
      { ...valid, surface: 'waiting_room' },
      { ...valid, outcome: 'retrying' },
      { ...valid, attempt: 0 },
      { ...valid, attempt: 4 },
      { ...valid, attempt: 1.5 },
      { ...valid, duration_ms: Number.POSITIVE_INFINITY },
      { ...valid, duration_ms: -1 },
      { ...valid, duration_ms: 10_001 },
      { ...valid, client_family: 'mobile' },
    ]
    for (const payload of invalid) {
      expect(
        getAxiomOnlyLogEvent({
          axiomEvent: ADS_FIRST_PARTY_VIEW_ACK_EVENT,
          ...payload,
        }),
      ).toBeNull()
    }
    expect(getAxiomOnlyLogEvent(valid, ADS_FIRST_PARTY_VIEW_ACK_EVENT)).toEqual(
      {
        event: ADS_FIRST_PARTY_VIEW_ACK_EVENT,
        data: valid,
      },
    )
  })

  test('keeps only advertiser correlation and content-free dimensions on conversion postbacks', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_EXTERNAL_CONVERSION_POSTBACK_EVENT,
        channel: 's2s',
        selected_rail: 'identity_email',
        email_present: false,
        email_hash_present: true,
        email_hash_valid: true,
        outcome: 'accepted',
        rejection_reason: 'none',
        event_type: 'signup_completed',
        traffic_class: 'test',
        primary_allocation_cohort: 'drizz',
        settlement_status: 'not_billable',
        charged_cents: 0,
        duration_ms: 8,
        api_key: 'fbadv_private',
        key_prefix: 'fbadv_123',
        bfcid: 'bfc_test_1.private',
        event_id: 'private-event',
        campaign_id: 'campaign-private',
        advertiser_id: 'advertiser-private',
        user_id: 'user-private',
        email: 'private@example.com',
        em: 'a'.repeat(64),
        userData: { em: 'a'.repeat(64) },
        url: 'https://partner.example/private',
        body: { private: true },
        error: new Error('private failure'),
      }),
    ).toEqual({
      event: ADS_EXTERNAL_CONVERSION_POSTBACK_EVENT,
      data: {
        channel: 's2s',
        advertiser_id: 'advertiser-private',
        selected_rail: 'identity_email',
        email_present: false,
        email_hash_present: true,
        email_hash_valid: true,
        outcome: 'accepted',
        rejection_reason: 'none',
        event_type: 'signup_completed',
        traffic_class: 'test',
        primary_allocation_cohort: 'drizz',
        settlement_status: 'not_billable',
        charged_cents: 0,
        duration_ms: 8,
      },
    })
  })

  test('keeps only closed click-id shape labels on the postback census', () => {
    const base = {
      axiomEvent: ADS_EXTERNAL_CONVERSION_POSTBACK_EVENT,
      channel: 's2s',
      outcome: 'rejected',
      rejection_reason: 'invalid_click_id',
      event_type: 'unknown',
      traffic_class: 'unknown',
      primary_allocation_cohort: 'none',
      settlement_status: 'unknown',
      charged_cents: 0,
      duration_ms: 8,
    }
    for (const clickIdShape of ADS_EXTERNAL_CONVERSION_CLICK_ID_SHAPES) {
      expect(
        getAxiomOnlyLogEvent({
          ...base,
          click_id_shape: clickIdShape,
        })?.data,
      ).toMatchObject({ click_id_shape: clickIdShape })
    }

    const result = getAxiomOnlyLogEvent({
      ...base,
      click_id_shape: 'bfc_1.private-raw-click-value',
      advertiser_id: 'advertiser-1',
      api_key: 'fbadv_private',
    })
    expect(result?.data).not.toHaveProperty('click_id_shape')
    expect(JSON.stringify(result)).not.toContain('private')
  })

  test('keeps replay-mismatch field names and drops anything outside the vocabulary', () => {
    const base = {
      axiomEvent: ADS_EXTERNAL_CONVERSION_POSTBACK_EVENT,
      channel: 's2s',
      outcome: 'replay_mismatch',
      rejection_reason: 'none',
    }
    expect(
      getAxiomOnlyLogEvent({
        ...base,
        replay_mismatch_fields: 'value,occurred_at',
      })?.data,
    ).toEqual({
      channel: 's2s',
      outcome: 'replay_mismatch',
      rejection_reason: 'none',
      replay_mismatch_fields: 'value,occurred_at',
    })
    for (const leaked of [
      'value=4900',
      'value,private-event',
      ['value'],
      4900,
    ]) {
      const result = getAxiomOnlyLogEvent({
        ...base,
        replay_mismatch_fields: leaked,
      })
      expect(result?.data).not.toHaveProperty('replay_mismatch_fields')
      expect(result?.data).toMatchObject({ outcome: 'replay_mismatch' })
    }
  })

  test('accepts only closed selected rails and boolean identity presence flags', () => {
    const base = { axiomEvent: ADS_EXTERNAL_CONVERSION_POSTBACK_EVENT }
    for (const selectedRail of ADS_EXTERNAL_CONVERSION_SELECTED_RAILS) {
      expect(
        getAxiomOnlyLogEvent({
          ...base,
          selected_rail: selectedRail,
          email_present: true,
          email_hash_present: false,
          email_hash_valid: false,
        })?.data,
      ).toEqual({
        selected_rail: selectedRail,
        email_present: true,
        email_hash_present: false,
        email_hash_valid: false,
      })
    }
    for (const invalid of ['private@example.com', 'a'.repeat(64), 42, null]) {
      const result = getAxiomOnlyLogEvent({
        ...base,
        selected_rail: invalid,
        email_present: invalid,
        email_hash_present: invalid,
        email_hash_valid: invalid,
        advertiser_id: { raw: 'private-id' },
      })
      expect(result?.data).toEqual({})
    }
  })

  test('drops a non-string channel from the postback census', () => {
    const result = getAxiomOnlyLogEvent({
      axiomEvent: ADS_EXTERNAL_CONVERSION_POSTBACK_EVENT,
      channel: 42,
      outcome: 'accepted',
      rejection_reason: 'none',
      event_type: 'signup_completed',
      traffic_class: 'test',
      primary_allocation_cohort: 'drizz',
      settlement_status: 'not_billable',
      charged_cents: 0,
      duration_ms: 8,
    })
    expect(result?.data).not.toHaveProperty('channel')
  })

  test('keeps only bounded campaign ingress evidence fields', () => {
    expect(
      getAxiomOnlyLogEvent({
        axiomEvent: ADS_CAMPAIGN_INGRESS_EVIDENCE_EVENT,
        evidence_version: 'campaign_ingress_evidence_v1',
        evidence_id: 'che_0123456789abcdef0123456789abcdef',
        advertiser_id: 'advertiser-1',
        campaign_id: 'campaign-1',
        campaign_config_revision: 4,
        binding_status: 'independently_bound',
        outcome: 'joined',
        rail: 's2s_postback',
        traffic_class: 'real',
        traffic_class_version: 'traffic_class_v1',
        source_event_id: 'partner-private-id',
        click_id: 'bfc_private',
        receiver_secret: 'private',
        email: 'private@example.com',
        ip: '192.0.2.1',
        user_agent: 'private-agent',
      }),
    ).toEqual({
      event: ADS_CAMPAIGN_INGRESS_EVIDENCE_EVENT,
      data: {
        evidence_version: 'campaign_ingress_evidence_v1',
        evidence_id: 'che_0123456789abcdef0123456789abcdef',
        advertiser_id: 'advertiser-1',
        campaign_id: 'campaign-1',
        campaign_config_revision: 4,
        binding_status: 'independently_bound',
        outcome: 'joined',
        rail: 's2s_postback',
        traffic_class: 'real',
        traffic_class_version: 'traffic_class_v1',
      },
    })
  })
})

test('web showcase telemetry is separately validated and never manufactures Desktop experiment fields', () => {
  const result = getAxiomOnlyLogEvent({
    axiomEvent: ADS_SHOWCASE_PRESENTED_EVENT,
    placement_id: 'Desktop-Showcase:web',
    surface: 'freebuff_web_chat',
    format: 'showcase',
    client_family: 'web',
    client_event_id: '12345678-1234-4234-8234-123456789abc',
    sponsor_break_arm: 'unknown',
    policy_provenance: 'unavailable',
    showcase_variant: 'legacy',
    impUrl: 'secret',
    userId: 'secret',
    gravity_showcase_version: 'forged',
  })
  expect(result?.data).toMatchObject({
    placement_id: 'Desktop-Showcase:web',
    showcase_variant: 'legacy',
    policy_provenance: 'unavailable',
  })
  expect(result?.data).not.toHaveProperty('gravity_showcase_version')
  expect(result?.data).not.toHaveProperty('impUrl')
  expect(result?.data).not.toHaveProperty('userId')
  expect(
    getAxiomOnlyLogEvent({
      axiomEvent: ADS_SHOWCASE_PRESENTED_EVENT,
      placement_id: 'Desktop-Showcase:web',
      format: 'showcase',
      client_family: 'desktop',
    })?.data,
  ).toEqual({})
})

test('sponsor lifecycle retains dismissal lock semantics in the restricted sink', () => {
  for (const event of [
    'ads.break_shown',
    'ads.break_clicked',
    'ads.break_closed',
    ADS_SHOWCASE_PRESENTED_EVENT,
  ]) {
    const result = getAxiomOnlyLogEvent({
      axiomEvent: event,
      placement_id: 'Desktop-Showcase:web',
      surface: 'freebuff_web_chat',
      format: 'showcase',
      client_family: 'web',
      client_event_id: '12345678-1234-4234-8234-123456789abc',
      dismiss_lock_ms: 5000,
      lock_completed: false,
      userId: 'private',
      impUrl: 'private',
    })
    expect(result?.data).toMatchObject({
      dismiss_lock_ms: 5000,
      lock_completed: false,
    })
    expect(result?.data).not.toHaveProperty('userId')
    expect(result?.data).not.toHaveProperty('impUrl')
  }
})

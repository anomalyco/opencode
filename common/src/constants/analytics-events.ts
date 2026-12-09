/**
 * Enum of analytics event types used throughout the application
 */
export enum AnalyticsEvent {
  // Authenticated mapped-project consent funnel. Views require 50% visible
  // for one foreground second; choices are logged after the gateway saves.
  PROJECT_CONTRIBUTION_VIEWED = 'project_contribution_viewed',
  PROJECT_CONTRIBUTION_CHOICE_SAVED = 'project_contribution_choice_saved',
  // Cross-surface — DAU
  // Emitted exactly once per user-submitted message/prompt, on each surface,
  // and never sampled. `distinct_id` is the canonical codebuff Postgres user
  // id on every surface, so unique-users of this event gives accurate
  // per-surface DAU (filter on the `surface` property) and a combined DAU (no
  // filter). The `surface` property is one of: cli, web, chat, desktop, cloud
  // (web = the freebuff.com builder, cloud = connected-repo builder projects).
  // A native app's send reports its platform instead, ios or android, from
  // any screen (messageSentSurface).
  // Emission points: cli client analytics; chat's stream route (server-side);
  // desktop's analytics module; web/cloud via the Convex send mutation
  // (PostHog + Axiom, both direct from Convex — see convex/analytics.ts).
  MESSAGE_SENT = 'message_sent',
  PRODUCT_FUNNEL_STEP = 'freebuff.product_funnel_step',
  // The standard project KPI event (docs/project-kpis.md): one event for every
  // project in common/src/kpis/projects.ts, so a project adds tracking with no
  // enum entry. `project`: a project id; `action`: snake_case verb; `result`:
  // success | failure | null; `surface`: web | desktop | mobile | cli | server;
  // plus the caller's bounded properties. Never sampled.
  PROJECT_EVENT = 'project_event',

  // Cross-surface — engaged time
  // Emitted once per minute of *active engagement* on each surface (cli / web /
  // chat / cloud / desktop) while the user is present (visible+focused for
  // browser surfaces, recently-active for the CLI) and not idle. Never sampled.
  // `distinct_id` is the canonical user id where available (anonymous/device id
  // otherwise). Because interval = 1 minute, a raw event COUNT equals minutes
  // spent: sum per product = Total count broken down by `surface`; average per
  // user = "Average count per user" broken down by `surface`. See
  // common/src/util/engagement-tracker.ts.
  PRODUCT_ACTIVE_MINUTE = 'product_active_minute',

  // Freebuff Cloud feature use: one event per publish, member invite,
  // integration, custom link, AI credential connect or delivery step.
  // Emitted from Convex's `recordCloudFeatureUsage` (PostHog + Axiom, via
  // convex/analytics.ts) under the canonical codebuff user id. Properties:
  // `feature` (one of CLOUD_FEATURES) and `project_id` (the Convex project id)
  // when the use belongs to a project. Never carries the branch or PR detail.
  CLOUD_FEATURE_USED = 'cloud_feature_used',

  // CLI
  APP_LAUNCHED = 'cli.app_launched',
  FINGERPRINT_GENERATED = 'cli.fingerprint_generated',
  CHANGE_DIRECTORY = 'cli.change_directory',
  INVALID_COMMAND = 'cli.invalid_command',
  KNOWLEDGE_FILE_UPDATED = 'cli.knowledge_file_updated',
  LOGIN = 'cli.login',
  // Login funnel — the path between launch and a successful `cli.login`.
  // Emitted from login-flow.ts (the chokepoint both the modal and the
  // `login` command share); all tagged with `via` (modal | plain_command).
  LOGIN_STARTED = 'cli.login_started',
  LOGIN_FAILED = 'cli.login_failed',
  LOGIN_TIMEOUT = 'cli.login_timeout',
  LOGIN_ABORTED = 'cli.login_aborted',
  SLASH_MENU_ACTIVATED = 'cli.slash_menu_activated',
  SLASH_COMMAND_USED = 'cli.slash_command_used',
  TERMINAL_BROKER_SPAWN_FAILED = 'cli.terminal_broker_spawn_failed',
  TERMINAL_WATCHDOG_FAILED = 'cli.terminal_watchdog_failed',
  TERMINAL_COMMAND_COMPLETED = 'cli.terminal_command_completed',
  // Client-side process floods, which nothing server-side can see (the
  // 2026-09-23 "conhost and powershell flood" report). HELPER_PROCESS_FLOOD
  // fires when the live count of one KIND of helper crosses its threshold —
  // `scope: 'owned'` counts children this process spawned and still holds;
  // `scope: 'machine'` is a Windows-only count of powershell/conhost/bash
  // processes on the whole machine, the symptom users actually see.
  // HELPER_OUTLIVED_PARENT fires when a helper is found still running after the
  // process that spawned it is gone (a leaked terminal watchdog). Counts only —
  // never command lines, paths or process names beyond a fixed allowlist.
  // Rate-limited per kind at the emit site; see common/src/util/helper-process-census.ts.
  CLI_HELPER_PROCESS_FLOOD = 'cli.helper_process_flood',
  CLI_HELPER_OUTLIVED_PARENT = 'cli.helper_outlived_parent',
  UPDATE_CODEBUFF_FAILED = 'cli.update_codebuff_failed',
  // A fatal exit (uncaught exception / unhandled rejection) of the PREVIOUS
  // launch, shipped by the next one: the crashing process can only write a
  // local report before process.exit. Bounded payload: label, error name,
  // truncated message and top stack frames, crashed version, platform,
  // uptime, and whether a Freebuff hour was held (resumable).
  CLI_FATAL_CRASH = 'cli.fatal_crash',
  FEEDBACK_BUTTON_HOVERED = 'cli.feedback_button_hovered',
  FOLLOWUP_CLICKED = 'cli.followup_clicked',
  SUGGESTED_PROMPT_SHOWN = 'cli.suggested_prompt_shown',
  SUGGESTED_PROMPT_CLICKED = 'cli.suggested_prompt_clicked',
  // Sampled per eligible transcript slot; use response_id to recover the
  // response-length distribution without ingesting every user's full stream.
  CLI_INLINE_AD_SLOT_ELIGIBLE = 'cli.inline_ad_slot_eligible',
  // Backend
  CREDIT_GRANT = 'backend.credit_grant',
  CREDIT_CONSUMED = 'backend.credit_consumed',
  MALFORMED_TOOL_CALL_JSON = 'backend.malformed_tool_call_json',
  UNKNOWN_TOOL_CALL = 'backend.unknown_tool_call',

  // Backend - Database Operations
  ADVISORY_LOCK_CONTENTION = 'backend.advisory_lock_contention',
  TRANSACTION_RETRY_THRESHOLD_EXCEEDED = 'backend.transaction_retry_threshold_exceeded',

  // Web
  SIGNUP = 'web.signup',

  // Web - Authentication
  AUTH_LOGIN_STARTED = 'auth.login_started',
  AUTH_LOGOUT_COMPLETED = 'auth.logout_completed',

  // Web - Cookie Consent
  COOKIE_CONSENT_ACCEPTED = 'cookie_consent.accepted',
  COOKIE_CONSENT_DECLINED = 'cookie_consent.declined',

  // Web - Onboarding
  ONBOARDING_STEP_COMPLETED = 'onboarding_step_completed',
  ONBOARDING_STEP_VIEWED = 'onboarding_step_viewed',
  ONBOARDING_PM_SELECTED = 'onboarding_pm_selected',
  ONBOARDING_EDITOR_OPENED = 'onboarding_editor_opened',

  // Web - Onboard Page
  ONBOARD_PAGE_CD_COMMAND_COPIED = 'onboard_page.cd_command_copied',
  ONBOARD_PAGE_RUN_COMMAND_COPIED = 'onboard_page.run_command_copied',
  ONBOARD_PAGE_INSTALL_COMMAND_COPIED = 'onboard_page.install_command_copied',

  // Web - Creator Attribution
  CODEBUFF_REFERRER_ATTRIBUTED = 'codebuff.referrer_attributed',

  // Web - Install Dialog
  INSTALL_DIALOG_CD_COMMAND_COPIED = 'install_dialog.cd_command_copied',
  INSTALL_DIALOG_RUN_COMMAND_COPIED = 'install_dialog.run_command_copied',
  INSTALL_DIALOG_INSTALL_COMMAND_COPIED = 'install_dialog.install_command_copied',

  // Web - Home Page
  HOME_FEATURE_LEARN_MORE_CLICKED = 'home.feature_learn_more_clicked',
  HOME_INSTALL_COMMAND_COPIED = 'home.install_command_copied',
  HOME_TRY_FREE_CLICKED = 'home.try_free_clicked',
  HOME_TESTIMONIAL_CLICKED = 'home.testimonial_clicked',
  HOME_CTA_INSTALL_GUIDE_CLICKED = 'home.cta_install_guide_clicked',
  HOME_COMPETITION_TAB_CHANGED = 'home.competition_tab_changed',

  // Web - Demo Terminal
  DEMO_TERMINAL_COMMAND_EXECUTED = 'demo_terminal.command_executed',
  DEMO_TERMINAL_HELP_VIEWED = 'demo_terminal.help_viewed',
  DEMO_TERMINAL_OPTIMIZE_REQUESTED = 'demo_terminal.optimize_requested',
  DEMO_TERMINAL_FIX_MEMORY_LEAK = 'demo_terminal.fix_memory_leak',
  DEMO_TERMINAL_REFACTOR_REQUESTED = 'demo_terminal.refactor_requested',
  DEMO_TERMINAL_FEATURE_REQUESTED = 'demo_terminal.feature_requested',
  DEMO_TERMINAL_THEME_CHANGED = 'demo_terminal.theme_changed',

  // Web - UI Components
  TOAST_SHOWN = 'toast.shown',

  // Web - API
  AGENT_RUN_VALIDATION_ERROR = 'api.agent_run_validation_error',
  AGENT_RUN_CREATION_ERROR = 'api.agent_run_creation_error',
  AGENT_RUN_COMPLETION_ERROR = 'api.agent_run_completion_error',
  ME_VALIDATION_ERROR = 'api.me_validation_error',
  CHAT_COMPLETIONS_AUTH_ERROR = 'api.chat_completions_auth_error',
  CHAT_COMPLETIONS_VALIDATION_ERROR = 'api.chat_completions_validation_error',
  CHAT_COMPLETIONS_GENERATION_STARTED = 'api.chat_completions_generation_started',
  CHAT_COMPLETIONS_ERROR = 'api.chat_completions_error',

  // Web - Usage API
  USAGE_API_AUTH_ERROR = 'api.usage_auth_error',

  // Web - Search API
  WEB_SEARCH_AUTH_ERROR = 'api.web_search_auth_error',
  WEB_SEARCH_VALIDATION_ERROR = 'api.web_search_validation_error',
  WEB_SEARCH_INSUFFICIENT_CREDITS = 'api.web_search_insufficient_credits',
  WEB_SEARCH_ERROR = 'api.web_search_error',
  WEB_SEARCH_RATE_LIMITED = 'api.web_search_rate_limited',

  WEB_FETCH_AUTH_ERROR = 'api.web_fetch_auth_error',
  WEB_FETCH_RATE_LIMITED = 'api.web_fetch_rate_limited',
  WEB_FETCH_VALIDATION_ERROR = 'api.web_fetch_validation_error',
  WEB_FETCH_ERROR = 'api.web_fetch_error',

  DOCS_SEARCH_REQUEST = 'api.docs_search_request',
  DOCS_SEARCH_AUTH_ERROR = 'api.docs_search_auth_error',
  DOCS_SEARCH_VALIDATION_ERROR = 'api.docs_search_validation_error',
  DOCS_SEARCH_ERROR = 'api.docs_search_error',
  DOCS_SEARCH_RATE_LIMITED = 'api.docs_search_rate_limited',
  // POST /api/v1/client-events (COD-1719): the native apps' event batch.
  CLIENT_EVENTS_AUTH_ERROR = 'api.client_events_auth_error',
  CLIENT_EVENTS_VALIDATION_ERROR = 'api.client_events_validation_error',

  GRAVITY_INDEX_REQUEST = 'api.gravity_index_request',
  GRAVITY_INDEX_AUTH_ERROR = 'api.gravity_index_auth_error',
  GRAVITY_INDEX_VALIDATION_ERROR = 'api.gravity_index_validation_error',
  GRAVITY_INDEX_ERROR = 'api.gravity_index_error',
  GRAVITY_INDEX_RATE_LIMITED = 'api.gravity_index_rate_limited',

  // Web - Feedback API
  FEEDBACK_SUBMITTED = 'api.feedback_submitted',
  FEEDBACK_AUTH_ERROR = 'api.feedback_auth_error',
  FEEDBACK_VALIDATION_ERROR = 'api.feedback_validation_error',

  // Feedback hub - the Axiom mirror (docs/freebuff-feedback-hub.md §14).
  // One row per feedback_item the hub inserted or changed, from EVERY source:
  // support email, Discord, GitHub, the in-product forms, CLI and Desktop.
  // STOPPED 2026-10-06 with the frozen hub; kept so its history stays promoted
  // to the `event` column.
  FEEDBACK_ITEM_INGESTED = 'feedback.item_ingested',
  // Emitted at the door by the surface that RECEIVED the message, so a
  // submission is queryable even when the store write fails or Convex is
  // unconfigured. Three doors tell themselves apart by `data.source`: the
  // CLI/Desktop/SDK POST (`cli` | `desktop` | `sdk`), the in-app issue form
  // (`issue_report`) and the in-app feedback widget (`feedback_message`).
  // Read it with `scripts/logs/feedback-stream.ts`. Deliberately a different
  // name from the hub mirror above: one means "a person pressed send", the
  // other "the hub holds this".
  FEEDBACK_RECEIVED = 'feedback.received',

  // Web - Logs ingest API (client logs/events → BigQuery)
  LOGS_INGEST_AUTH_ERROR = 'api.logs_ingest_auth_error',
  LOGS_INGEST_VALIDATION_ERROR = 'api.logs_ingest_validation_error',
  LOGS_INGEST_RATE_LIMITED = 'api.logs_ingest_rate_limited',

  // Web - Ads API
  ADS_API_AUTH_ERROR = 'api.ads_auth_error',
  ADS_FETCH_COMPLETED = 'ads.fetch_completed',
  ADS_IMPRESSION_RECORDED = 'ads.impression_recorded',
  ADS_CLICKED = 'ads.clicked',
  ADS_FIRST_PARTY_DECISION = 'ads.first_party_decision',
  ADS_FIRST_PARTY_SETTLEMENT = 'ads.first_party_settlement',
  // Provider-ledger snapshot. Keep the latest fetched_at per UTC day before
  // summing; today's row is explicitly partial. No per-user identity.
  ADS_GRAVITY_REVENUE_DAILY = 'ads.gravity_revenue_daily',
  // Our own Gravity counts from Postgres `ad_impression` per UTC day,
  // placement, surface, client, render format and traffic class, set beside
  // ads.gravity_revenue_daily. Restated hourly: keep the latest computed_at per
  // day. No per-user identity.
  ADS_GRAVITY_RECONCILIATION_DAILY = 'ads.gravity_reconciliation_daily',
  ADS_FIRST_PARTY_VIEW_ACK = 'ads.first_party_view_ack',
  /**
   * The CLI dock was expanded into its detail panel (COD-457). A UI gesture,
   * NOT an impression and never billable: deduped per `impUrl` per app
   * session, so opening the same ad ten times is one expansion.
   */
  ADS_DOCK_EXPANDED = 'ads.dock_expanded',
  /** The detail panel closed, with the method that closed it and the dwell. */
  ADS_DOCK_COLLAPSED = 'ads.dock_collapsed',

  // Web - Advertiser funnel (the BUYER side: /advertisers pitch → /ads console).
  // Distinct from the `ads.*` serving events above, which are the viewer side.
  // Properties are enums, lengths, amounts and ids only — never advertiser
  // free text, URLs or emails. See
  // freebuff/web/src/components/advertisers/analytics.knowledge.md.
  ADVERTISER_LANDING_VIEWED = 'advertiser.landing_viewed',
  ADVERTISER_LANDING_CTA_CLICKED = 'advertiser.landing_cta_clicked',
  /** A hero surface tab (CLI/Desktop/Web/Mobile) was picked by hand. */
  ADVERTISER_LANDING_SURFACE_SELECTED = 'advertiser.landing_surface_selected',
  ADVERTISER_EXPERT_FORM_OPENED = 'advertiser.expert_form_opened',
  ADVERTISER_EXPERT_FORM_SUBMITTED = 'advertiser.expert_form_submitted',
  ADVERTISER_EXPERT_FORM_FAILED = 'advertiser.expert_form_failed',
  /** Authenticated advertiser signup reached (also covers an existing login). */
  ADVERTISER_SIGNED_IN = 'advertiser.signed_in',
  ADVERTISER_CAMPAIGN_PREVIEW_ACCEPTED = 'advertiser.campaign_preview_accepted',
  /** Server-confirmed outcomes, using the browser's email identity. */
  ADVERTISER_CARD_SETUP_COMPLETED = 'advertiser.card_setup_completed',
  ADVERTISER_CAMPAIGN_SUBMITTED = 'advertiser.campaign_submitted',
  ADVERTISER_SIGNUP_STARTED = 'advertiser.signup_started',
  ADVERTISER_SIGNUP_SUBMITTED = 'advertiser.signup_submitted',
  ADVERTISER_SIGNUP_FAILED = 'advertiser.signup_failed',
  ADVERTISER_EMAIL_VERIFIED = 'advertiser.email_verified',
  ADVERTISER_EMAIL_VERIFY_FAILED = 'advertiser.email_verify_failed',
  ADVERTISER_AGREEMENT_ACCEPTED = 'advertiser.agreement_accepted',
  /** A step of the guided setup (CampaignSetupProgress) was shown. */
  ADVERTISER_ONBOARDING_STEP_VIEWED = 'advertiser.onboarding_step_viewed',
  /** Guided setup could not draft a campaign from the advertiser's website. */
  ADVERTISER_CAMPAIGN_PREFILL_FAILED = 'advertiser.campaign_prefill_failed',
  ADVERTISER_CAMPAIGN_TYPE_SELECTED = 'advertiser.campaign_type_selected',
  ADVERTISER_BUILDER_OPENED = 'advertiser.builder_opened',
  ADVERTISER_BUILDER_SECTION_TOUCHED = 'advertiser.builder_section_touched',
  /** The builder's preview was switched to another ad format. */
  ADVERTISER_BUILDER_PREVIEW_SWITCHED = 'advertiser.builder_preview_switched',
  ADVERTISER_BUILDER_VALIDATION_FAILED = 'advertiser.builder_validation_failed',
  /** Left the builder (navigated away, closed the tab) without saving. */
  ADVERTISER_BUILDER_ABANDONED = 'advertiser.builder_abandoned',
  ADVERTISER_CAMPAIGN_SAVED = 'advertiser.campaign_saved',
  ADVERTISER_TARGET_COST_GUIDANCE_SHOWN = 'advertiser.target_cost_guidance_shown',
  ADVERTISER_TARGET_COST_SAVED = 'advertiser.target_cost_saved',
  ADVERTISER_CAMPAIGN_SAVE_FAILED = 'advertiser.campaign_save_failed',
  ADVERTISER_CREATIVE_SAVED = 'advertiser.creative_saved',
  ADVERTISER_CAMPAIGN_LIFECYCLE_ACTION = 'advertiser.campaign_lifecycle_action',
  ADVERTISER_TOPUP_OPENED = 'advertiser.topup_opened',
  ADVERTISER_TOPUP_CHECKOUT_STARTED = 'advertiser.topup_checkout_started',
  ADVERTISER_TOPUP_CHECKOUT_FAILED = 'advertiser.topup_checkout_failed',
  ADVERTISER_CARD_SETUP_STARTED = 'advertiser.card_setup_started',
  ADVERTISER_CARD_SETUP_FAILED = 'advertiser.card_setup_failed',
  ADVERTISER_API_KEY_CREATED = 'advertiser.api_key_created',
  ADVERTISER_MEMBER_INVITED = 'advertiser.member_invited',
  // Paid provider API funnel (freebuff/web/src/lib/paid-api-analytics.ts).
  // Mutations are server-side so web and Desktop both count; distinct_id is
  // the Postgres user id. FUNDED fires from the Stripe webhook in `web`, once
  // per newly credited payment.
  PAID_API_PAGE_VIEWED = 'paid_api.page_viewed',
  PAID_API_CHECKOUT_STARTED = 'paid_api.checkout_started',
  PAID_API_CARD_SETUP_STARTED = 'paid_api.card_setup_started',
  PAID_API_AUTO_TOPUP_CHANGED = 'paid_api.auto_topup_changed',
  PAID_API_KEY_CREATED = 'paid_api.key_created',
  PAID_API_KEY_REVOKED = 'paid_api.key_revoked',
  PAID_API_FUNDED = 'paid_api.funded',
  // Server-side: the off-page facts the browser cannot see. distinct_id is the
  // Postgres user id (the browser identifies by email), so these count and
  // trend but do not join a browser funnel. Top-up CREDITS are not here: the
  // Stripe webhook runs in the `web` service; read `ad_spend_ledger` instead.
  ADVERTISER_CREATED = 'advertiser.created',
  ADVERTISER_CAMPAIGN_APPROVED = 'advertiser.campaign_approved',
  ADVERTISER_CAMPAIGN_REJECTED = 'advertiser.campaign_rejected',
  ADVERTISER_CAMPAIGN_CHANGES_REQUESTED = 'advertiser.campaign_changes_requested',

  // Web - Token Count API
  TOKEN_COUNT_REQUEST = 'api.token_count_request',
  TOKEN_COUNT_AUTH_ERROR = 'api.token_count_auth_error',
  TOKEN_COUNT_VALIDATION_ERROR = 'api.token_count_validation_error',
  TOKEN_COUNT_ERROR = 'api.token_count_error',

  // Freebuff - Creator Attribution
  FREEBUFF_REFERRER_ATTRIBUTED = 'freebuff.referrer_attributed',

  // Freebuff - Referral program server lifecycle (emitted from packages/billing
  // via the server logger → Axiom `event` column).
  FREEBUFF_REFERRAL_REDEEMED = 'freebuff.referral.redeemed',
  // A redemption attempt that hit one of the one-shot eligibility guards
  // (signup_too_old, user_banned, reverse_referral, self_referral). Deliberately EXCLUDES the two repeat-prone errors —
  // invalid_code (cookie intentionally kept for legacy codes) and
  // already_referred (cookie can outlive redemption on the /onboard RSC hop)
  // — which would otherwise re-fire on every <=10-min token mint; those log
  // at debug only. Without this event, a "my friend's invite didn't count"
  // support case is undiagnosable — the guards otherwise return silently.
  FREEBUFF_REFERRAL_REDEEM_FAILED = 'freebuff.referral.redeem_failed',
  // Attribution went through and the referred user redeemed from an IP or
  // browser the REFERRER was recently seen on. Informational only: this is
  // also exactly what a genuine in-person referral looks like ("try it,
  // here's my laptop").
  FREEBUFF_REFERRAL_SOCK_SIGNAL = 'freebuff.referral.sock_signal',
  // The referred friend's FIRST product use: `referral_v2.activated_at` was
  // just stamped (packages/billing/src/referral-v2.ts). To PostHog, for the
  // Referrals dashboard's activations-per-day tile. `accessTier`: full |
  // limited at that first use; `referrerId`. A later tier upgrade of the same
  // referral does not repeat it.
  FREEBUFF_REFERRAL_ACTIVATED = 'freebuff.referral.activated',
  // The Desktop welcome's "Invite by email": a signed-in account sent its
  // `/?ref=` link to a friend's address, which starts the Resend "Friend
  // invited" sequence (freebuff-web `/api/workspace/referral-invite`).
  // `domain`: the invitee's mail domain; never the address.
  FREEBUFF_REFERRAL_INVITE_SENT = 'freebuff.referral.invite_sent',
  // Every invite placement in the web and hosted Desktop workspace ("Give your
  // friends unlimited free coding"; docs/referrals.md lists them). The name is
  // the first one's, the first-prompt card. `action`: shown | opened (a panel
  // opened on a click) | copied | copy_failed | dismissed (X or Escape only) |
  // invite_sent | invite_failed (with the email invite's `outcome`);
  // `placement`: dock (the first-prompt card; absent before 2026-11) | inline
  // | sidebar | settings; `qualifying`: 0-3 referred signups so far;
  // `themes_unlocked`; `arm` where an experiment placed the invite. The old
  // local Desktop renderer reports the user actions as desktop.feature_used
  // `theme_referral.*` instead.
  FREEBUFF_THEME_REFERRAL_PROMPT = 'freebuff.theme_referral_prompt',
  // The workspace streak popup opened from the New tab's chip or the sidebar
  // row (web and hosted Desktop). `placement`: chip | sidebar; `surface`:
  // web | desktop; `streak`: the current streak in days (null before the
  // streak loaded). Who actually looks at the streak.
  FREEBUFF_ARTIFACT_USAGE = 'freebuff.artifact_usage',
  // An inline visual in a chat reply (web and hosted Desktop), inline-visual-usage.ts. `action`:
  // rendered | fallback (shown as text) | saved (as `kind`); `blocks`: the block names drawn;
  // `originApp`: web | desktop. The server's per-turn sizes are the Axiom event of the same name.
  FREEBUFF_INLINE_VISUAL = 'freebuff.inline_visual',
  // Desktop Companions usage: `action` names what happened (companion-usage.ts in the workspace);
  // counts, ids and small enums only, never message text, file names or window titles.
  FREEBUFF_COMPANION = 'freebuff.companion',
  // A Cloud chat's undo or redo as the server ended it (web desktop-cloud/chat-revert.ts):
  // the click is the browser's `turn_action` funnel step. `action`: undo | redo;
  // `outcome`: succeeded | failed; `run_id` (the undo's boundary turn; absent for a redo);
  // `thread_id`; `error_status`: the refusal's HTTP status on a failure (499 the browser left, 500 unknown).
  FREEBUFF_TURN_ACTION_OUTCOME = 'freebuff.turn_action_outcome',
  FREEBUFF_STREAK_OPENED = 'freebuff.streak.opened',
  // Outcome events whose failures were already logged (COD-1727): each is the
  // denominator its failure line lacked. Bounded values only.
  // One per signed-in, unbanned dictation request (web/src/app/api/v1/dictation/_post.ts).
  // `outcome`: succeeded | failed; `reason` (failed only): rate_limited | unavailable |
  // transcribe_failed | bad_recording | cancelled | error; `duration_bucket`: the recording,
  // lt_5s | 5_15s | 15_30s | 30_60s | gte_60s | unknown; `latency_bucket`: lt_1s | 1_3s |
  // 3_10s | gte_10s; `surface`: web | desktop | unknown; `provider` (once transcription
  // starts): openai | cf_whisper, the one answering or last asked. GPC/DNT: Axiom only, no user.
  FREEBUFF_DICTATION_OUTCOME = 'freebuff.dictation.outcome',
  // The bell acted on (notifications/notification-analytics.ts), never per delivery.
  // `action`: opened | tapped | cleared; `unread`: the unread count, capped at 10;
  // `trigger` and `was_unread` on tapped; `surface`: web | desktop.
  FREEBUFF_NOTIFICATION_INBOX = 'freebuff.notification_inbox',
  // An XP level claimed (fn-registry/entries/xp-rewards.ts), server-side, once per
  // claim created. `tier`: full | limited; `reward_key`: the XP_LEVELS key.
  FREEBUFF_XP_CLAIMED = 'freebuff.xp.claimed',
  // A one-time quest's button on the Rewards page. `quest`: discord | site | github | work_email;
  // `surface`: web | desktop.
  FREEBUFF_XP_QUEST_OPENED = 'freebuff.xp.quest_opened',
  // A ban appeal decided (packages/internal/src/ban-appeal.ts), Axiom only: no user
  // id, so it never reaches PostHog. `outcome`: reversed | upheld; `stage`: signature
  // | reinstate; `reason` (upheld): the BanAppealRefusal; `reversed_count`; `appeal_id`.
  FREEBUFF_BAN_APPEAL_OUTCOME = 'freebuff.ban_appeal.outcome',
  // The workspace's Integrations page, to rank INTEGRATION_CATEGORIES by what
  // people want. `action`: category_opened (`category`) | connect_clicked
  // (`app`, `from`: a category id | search | connected, `position`: 0-based
  // in that list, absent for connected) | connected (`app`, `from`: the
  // account appeared while the page waited) | search_more_clicked.
  FREEBUFF_INTEGRATIONS_PAGE = 'freebuff.integrations_page',
  // Freebuff - Get Started Page (sign-up, then Freebuff Desktop; in order:
  //   viewed → sign_in_clicked → signed_in → eligibility_resolved →
  //   [connect_github_clicked] → web_clicked | freebuff.desktop_download_clicked
  //   (location get_started)).
  // Every get_started event carries a `referrer` prop (the inviter's name) for
  // per-referrer funnel breakdowns.
  FREEBUFF_GET_STARTED_VIEWED = 'freebuff.get_started_viewed',
  FREEBUFF_GET_STARTED_SIGN_IN_CLICKED = 'freebuff.get_started_sign_in_clicked',
  FREEBUFF_GET_STARTED_SIGNED_IN = 'freebuff.get_started_signed_in',
  FREEBUFF_EMAIL_AUTH = 'freebuff.email_auth',
  FREEBUFF_AUTH_STEP = 'freebuff.auth_step',
  FREEBUFF_GET_STARTED_ELIGIBILITY_RESOLVED = 'freebuff.get_started_eligibility_resolved',
  FREEBUFF_GET_STARTED_CONNECT_GITHUB_CLICKED = 'freebuff.get_started_connect_github_clicked',
  FREEBUFF_GET_STARTED_WEB_CLICKED = 'freebuff.get_started_web_clicked',
  // Deprecated (previous get-started designs — no longer fired):
  FREEBUFF_GET_STARTED_INSTALL_COMMAND_COPIED = 'freebuff.get_started_install_command_copied',
  FREEBUFF_GET_STARTED_HELP_EXPANDED = 'freebuff.get_started_help_expanded',
  FREEBUFF_GET_STARTED_EDITOR_CLICKED = 'freebuff.get_started_editor_clicked',

  // Paid signup destinations. A handoff arrival is not a signup; compare the
  // signed-out entry with canonical web.signup and message_sent conversions.
  FREEBUFF_START_VIEWED = 'freebuff.start_viewed',
  FREEBUFF_START_SIGN_IN_CLICKED = 'freebuff.start_sign_in_clicked',
  FREEBUFF_START_SIGNED_IN = 'freebuff.start_signed_in',
  FREEBUFF_START_HANDOFF_EXPOSED = 'freebuff.start_handoff_exposed',
  FREEBUFF_START_HANDOFF_CLICKED = 'freebuff.start_handoff_clicked',
  FREEBUFF_START_HANDOFF_EMAIL_RESULT = 'freebuff.start_handoff_email_result',
  // An Android visitor tapped the handoff's Google Play button.
  FREEBUFF_START_ANDROID_STORE_CLICKED = 'freebuff.start_android_store_clicked',
  // An iPhone or iPad visitor tapped the handoff's App Store button.
  FREEBUFF_START_IOS_STORE_CLICKED = 'freebuff.start_ios_store_clicked',
  // A phone visitor tapped "Start in your browser" under the store button.
  FREEBUFF_START_BROWSER_CLICKED = 'freebuff.start_browser_clicked',
  // An Android Facebook/Instagram in-app browser's Google tap tried to open
  // the sign-in in Chrome; `outcome` is `opened` or `stayed` (signed in here).
  FREEBUFF_START_CHROME_HANDOFF = 'freebuff.start_chrome_handoff',

  // Freebuff - Chat
  // Emitted once per new-thread title generation attempt (server-side). The
  // `outcome` property is one of: generated | empty | unknown_model | error |
  // aborted. Carries `latencyMs`, `model`, and `titleLength` so the failure/
  // fallback rate and added latency are queryable.
  FREEBUFF_CHAT_TITLE_GENERATED = 'freebuff.chat_title_generated',
  FREEBUFF_TITLE_RATE_LIMITED = 'api.freebuff_title_rate_limited',
  FREEBUFF_QUICK_STATUS_RATE_LIMITED = 'api.freebuff_quick_status_rate_limited',

  // Freebuff - CLI landing page (/cli). Fired when the install command is
  // copied; `location` distinguishes hero vs install section. Lets us measure
  // install intent per campaign (utm_* ride along as super-properties) — the
  // best proxy conversion for CLI traffic, since CLI activation happens in a
  // separate identity space with no key back to the web landing.
  FREEBUFF_CLI_INSTALL_COMMAND_COPIED = 'freebuff.cli_install_command_copied',

  // Freebuff - Enterprise seat form (/enterprise). Fired by the server on each
  // stored submission: `seats`, `monthly_total_usd`, the screening `status`
  // and `qualified` (shown the booking link or not) with its reason codes,
  // country, network type and email-domain kind. No company, email or IP.
  // distinct_id is the browser's PostHog id when it sent one. The lead itself
  // is in Postgres `enterprise_lead` and the founders' inbox.
  FREEBUFF_ENTERPRISE_CONTACT_SUBMITTED = 'freebuff.enterprise_contact_submitted',

  // Freebuff - Desktop download CTAs (home hero, products row, /desktop).
  // Fired on every click of a download button; `location` distinguishes the
  // CTA, `platform` the build, and `repeat: true` marks a click we swallowed
  // because the same download had just started (the "did that work?" double
  // click) — a direct read on whether the click feedback is landing.
  FREEBUFF_DESKTOP_DOWNLOAD_CLICKED = 'freebuff.desktop_download_clicked',

  // Freebuff - the Desktop step after signing in from the homepage (every
  // account) or another landing (new accounts only). `viewed` fires when it
  // shows, `phone` true for the phone variant; `exited` when the visitor
  // leaves it for the browser workspace, `via` logo | menu.
  FREEBUFF_DESKTOP_WELCOME_VIEWED = 'freebuff.desktop_welcome_viewed',
  FREEBUFF_DESKTOP_WELCOME_EXITED = 'freebuff.desktop_welcome_exited',

  // Freebuff - a phone tapped its own app store button on the homepage or the
  // sign-in step. `store` is ios | android, `location` the button.
  FREEBUFF_MOBILE_APP_CLICKED = 'freebuff.mobile_app_clicked',

  // Native iOS/Android app events (COD-1719), ingested by
  // `POST /api/v1/client-events` (web) with the account id as distinct id and
  // `platform`/`appVersion` stamped by the server. The names and their props
  // are the allowlist in common/src/analytics/client-events.ts.
  MOBILE_APP_OPENED = 'mobile.app_opened',
  MOBILE_REVIEW_PROMPT = 'mobile.review_prompt',
  MOBILE_PUSH_TAPPED = 'mobile.push_tapped',
  MOBILE_FEATURE_USED = 'mobile.feature_used',
  MOBILE_CRASH_REPORT = 'mobile.crash_report',

  // Freebuff Web creation gate: the user's idea was screened as something Web
  // cannot build, and they clicked through to the surface we suggested.
  // `surface` is desktop | cli | unsupported. Pairs with the Convex
  // web_gate_decision row (which carries the same click) — PostHog answers
  // "did the redirect land?" across the funnel, Convex answers "for which
  // ideas?". Both exist because the Convex row cannot see what the user does
  // after leaving /web.
  FREEBUFF_WEB_GATE_REDIRECT_CLICKED = 'freebuff.web_gate_redirect_clicked',

  // Freebuff Web first-session onboarding. The details sequence runs in the
  // chat pane while the first build streams; its answers are composed into the
  // user's SECOND prompt, which is the drop-off metric this exists to move
  // (51% of Web projects never get one). `_STEP` fires per question with
  // whether it was answered or skipped, so the funnel shows which question
  // people bail on. `_FINISHED` carries `answered` (0-4) and `sent`.
  FREEBUFF_WEB_ONBOARDING_STEP = 'freebuff.web_onboarding_step',
  FREEBUFF_WEB_ONBOARDING_FINISHED = 'freebuff.web_onboarding_finished',
  // PostHog's own person-update event: carries only `$set`, so it updates the
  // person (here `onboarding_source`) without adding a custom event.
  PERSON_PROPERTIES_SET = '$set',

  // The workspace spotlight tour that follows the first build. `_STEP` fires
  // per pane shown (preview/database/logs/publish/chat); `_FINISHED` records
  // completed vs skipped and where they stopped.
  FREEBUFF_WEB_TOUR_STEP = 'freebuff.web_tour_step',
  FREEBUFF_WEB_TOUR_FINISHED = 'freebuff.web_tour_finished',

  // Freebuff - Cloud landing page (/cloud). Fired when a logged-out visitor
  // clicks a "Continue with GitHub" / "Connect your repo" CTA; `location`
  // distinguishes hero vs the migration/lovable section vs the final CTA. Best
  // proxy for cloud sign-up intent (utm_* ride along as super-properties).
  FREEBUFF_CLOUD_CONNECT_REPO_CLICKED = 'freebuff.cloud_connect_repo_clicked',
  FREEBUFF_CLOUD_BLANK_PROJECT_CLICKED = 'freebuff.cloud_blank_project_clicked',

  // Freebuff - Home Page
  FREEBUFF_HOME_INSTALL_COMMAND_COPIED = 'freebuff.home_install_command_copied',
  FREEBUFF_HOME_GITHUB_CLICKED = 'freebuff.home_github_clicked',
  FREEBUFF_HOME_INSTALL_GUIDE_EXPANDED = 'freebuff.home_install_guide_expanded',
  FREEBUFF_HOME_FAQ_OPENED = 'freebuff.home_faq_opened',

  // Freebuff - Merch store (/store, freebuff/web/src/lib/merch/store-analytics.ts).
  // Page views are PostHog's own $pageview. The purchase happens on Shopify's
  // checkout, so it is not here: the cart carries `_posthog_distinct_id` to
  // join an order back to its visitor.
  FREEBUFF_STORE_CATEGORY_SELECTED = 'freebuff.store_category_selected',
  FREEBUFF_STORE_PRODUCT_CLICKED = 'freebuff.store_product_clicked',
  FREEBUFF_STORE_PRODUCT_VIEWED = 'freebuff.store_product_viewed',
  FREEBUFF_STORE_OPTION_SELECTED = 'freebuff.store_option_selected',
  FREEBUFF_STORE_PHOTO_SELECTED = 'freebuff.store_photo_selected',
  FREEBUFF_STORE_ADD_TO_CART = 'freebuff.store_add_to_cart',
  FREEBUFF_STORE_CART_OPENED = 'freebuff.store_cart_opened',
  FREEBUFF_STORE_CART_QUANTITY_CHANGED = 'freebuff.store_cart_quantity_changed',
  FREEBUFF_STORE_CART_ITEM_REMOVED = 'freebuff.store_cart_item_removed',
  FREEBUFF_STORE_CHECKOUT_STARTED = 'freebuff.store_checkout_started',
  FREEBUFF_STORE_FAQ_OPENED = 'freebuff.store_faq_opened',

  // Freebuff - Home hero: the visitor committed to a product (`tab`, `surface`,
  // `action`; see HeroTabs.tsx). A hero Desktop download is instead
  // FREEBUFF_DESKTOP_DOWNLOAD_CLICKED at HOME_HERO_DOWNLOAD_LOCATION.
  // Report: `bun scripts/home-hero-funnel.ts`.
  FREEBUFF_HOME_HERO_SURFACE_CHOSEN = 'freebuff.home_hero_surface_chosen',

  // Freebuff - Home savings calculator CTA. Fires alongside
  // FREEBUFF_DESKTOP_DOWNLOAD_CLICKED (location: savings_calculator) but adds
  // what the visitor had configured at the moment they converted: `savings`
  // (the headline number they were looking at), `perSeat`, `seats`, `tools`
  // and `toolCount`. The question it exists to answer is whether a bigger
  // computed number actually converts better — bucket `savings` and compare
  // click-through, which the download event alone cannot show.
  FREEBUFF_HOME_SAVINGS_CTA_CLICKED = 'freebuff.home_savings_cta_clicked',

  // Freebuff - acquisition attribution (UTM / ad-click params captured as
  // super-properties; filter by utm_source, reddit_click_id, is_reddit_traffic)
  FREEBUFF_ATTRIBUTED = 'freebuff.attributed',
  FREEBUFF_AFFILIATE_SIGNUP = 'freebuff.affiliate.signup',
  FREEBUFF_AFFILIATE_ACTIVATION = 'freebuff.affiliate.activation',
  // Freebuff - Reddit ad funnel (filter in PostHog by reddit_click_id / utm_source)
  FREEBUFF_REDDIT_FUNNEL_CLI_INSTALLED = 'freebuff.reddit_funnel.cli_installed',
  FREEBUFF_REDDIT_FUNNEL_LOGIN = 'freebuff.reddit_funnel.login',
  FREEBUFF_REDDIT_FUNNEL_SIGN_UP = 'freebuff.reddit_funnel.sign_up',
  FREEBUFF_REDDIT_FUNNEL_FIRST_PROMPT = 'freebuff.reddit_funnel.first_prompt',
  FREEBUFF_REDDIT_FUNNEL_RETENTION_1D = 'freebuff.reddit_funnel.retention_1d',
  FREEBUFF_REDDIT_FUNNEL_RETENTION_7D = 'freebuff.reddit_funnel.retention_7d',
  FREEBUFF_REDDIT_FUNNEL_RETENTION_24D = 'freebuff.reddit_funnel.retention_24d',
  // Legacy surface-specific names retained for historical dashboards.
  FREEBUFF_REDDIT_FUNNEL_FIRST_PROMPT_CLI = 'freebuff.reddit_funnel.first_prompt_cli',
  FREEBUFF_REDDIT_FUNNEL_FIRST_PROMPT_WEB = 'freebuff.reddit_funnel.first_prompt_web',
  FREEBUFF_REDDIT_FUNNEL_FIRST_PROMPT_CHAT = 'freebuff.reddit_funnel.first_prompt_chat',
  FREEBUFF_REDDIT_FUNNEL_RETENTION_1D_CLI = 'freebuff.reddit_funnel.retention_1d_cli',
  FREEBUFF_REDDIT_FUNNEL_RETENTION_7D_CLI = 'freebuff.reddit_funnel.retention_7d_cli',
  FREEBUFF_REDDIT_FUNNEL_RETENTION_24D_CLI = 'freebuff.reddit_funnel.retention_24d_cli',
  FREEBUFF_REDDIT_FUNNEL_GRAVITY_AD_CLICK = 'freebuff.reddit_funnel.gravity_ad_click',

  // Freebuff web /chat ads experiment (server-rendered Gravity ads vs the
  // existing @gravity-ai/react inline slot; bucketed by user id — see
  // freebuff/web/src/app/chat/_components/ad-experiment.ts). Both events carry
  // `experiment` + `variant` so PostHog can break down exposure and CTR by arm.
  FREEBUFF_CHAT_ADS_EXPERIMENT_EXPOSED = 'freebuff.chat_ads.experiment_exposed',
  FREEBUFF_CHAT_ADS_AD_SHOWN = 'freebuff.chat_ads.ad_shown',

  // Freebuff Desktop (Electron app)
  // Mirrors the CLI's surface events so the desktop shows up in the same DAU /
  // login funnels. `message_sent` (above) is reused with `surface: 'desktop'`;
  // these capture the launch, auth, and per-turn activity unique to the app.
  DESKTOP_APP_LAUNCHED = 'desktop.app_launched',
  // The ATTEMPT, which `desktop.login` (the completion) cannot stand in for. A screen that gets
  // more people to press the button and a screen nobody presses look identical in completions
  // alone if sign-in itself is what breaks — and the first-run screen exists to move exactly this
  // number. `surface` says which control started it, so a change to one of them is separable.
  DESKTOP_LOGIN_STARTED = 'desktop.login_started',
  DESKTOP_LOGIN = 'desktop.login',
  // Every way device-code sign-in can fail on the client. Without it a user who
  // cannot sign in is INVISIBLE: `/api/auth/cli/code` answers 200 on all of
  // them (unreachable host, TLS interception, clock skew, an abandoned code),
  // so the server sees a healthy login it never hears about again.
  DESKTOP_LOGIN_FAILED = 'desktop.login_failed',
  DESKTOP_LOGOUT = 'desktop.logout',
  DESKTOP_THREAD_CREATED = 'desktop.thread_created',
  DESKTOP_THREAD_TITLED = 'desktop.thread_titled',
  DESKTOP_PROJECT_OPENED = 'desktop.project_opened',
  // Actual first successful creation; intent distinguishes automatic launch drafts from explicit actions.
  DESKTOP_PROJECT_CREATED = 'desktop.project_created',
  DESKTOP_PROJECT_REMOVED = 'desktop.project_removed',
  DESKTOP_TURN_COMPLETED = 'desktop.turn_completed',
  DESKTOP_FUNNEL_STEP = 'desktop.funnel_step',
  DESKTOP_ACQUISITION_STEP = 'desktop.acquisition_step',
  DESKTOP_FAILED_TURN_RECOVERY = 'desktop.failed_turn_recovery',
  DESKTOP_HARNESS_CHANGED = 'desktop.harness_changed',
  DESKTOP_MODEL_CHANGED = 'desktop.model_changed',
  DESKTOP_SKILL_RUN = 'desktop.skill_run',
  DESKTOP_QUEUE_SEND_NOW = 'desktop.queue_send_now',
  // Feature-adoption catch-all. ONE event for the long tail of desktop
  // features (panels, worktrees, diffs, skills, terminal, preview, …), keyed
  // by a bounded `feature` property from
  // `freebuff-desktop/src/shared/features.ts`. A single PostHog insight
  // ("desktop.feature_used, broken down by feature", unique users) answers
  // "what do people actually use?" for the whole app, and adding a feature
  // never means adding an event to this enum or to the sampling lists.
  //
  // Reserved for user-INTENT actions only — never render/effect churn. The
  // first-class desktop.* events above stay separate because they anchor
  // funnels (login, DAU, turns) or reliability alerts.
  DESKTOP_FEATURE_USED = 'desktop.feature_used',
  DESKTOP_AUTORUN_TOGGLED = 'desktop.autorun_toggled',
  DESKTOP_AUTORUN_SCOPE_SET = 'desktop.autorun_scope_set',
  // One per project understanding Desktop attempts, with its outcome (not_due,
  // check_failed, reported, …): services/project-understanding.ts.
  DESKTOP_PROJECT_UNDERSTANDING = 'desktop.project_understanding',
  // One-shot per process: which codex CLI the Codex harness resolved (or why
  // none). Answers "is the packaged app finding users' codex?" in the field,
  // where the stdout breadcrumb is unavailable.
  DESKTOP_CODEX_RESOLUTION = 'desktop.codex_resolution',
  // Sponsored ads interspersed into the transcript (server-side ads_* events
  // in web/api/v1/ads capture the fetch/impression/click ledger; these are the
  // desktop-surface funnels). `desktop.inline_ad_pool_reused` was retired
  // along with the head-pool model (ads are now inline parts capped at
  // MAX_MESSAGE_AD_COUNT); historical rows exist but nothing emits it. The
  // CLI's `cli.inline_ad_pool_reused` sibling remains Axiom-only.
  DESKTOP_AD_SHOWN = 'desktop.ad_shown',
  /** Disjoint focused/visible chat milliseconds and physical ad-count integrals. Axiom only. */
  DESKTOP_AD_DENSITY = 'desktop.ad_density',
  ADS_SHOWCASE_PRESENTED = 'ads.showcase_presented',
  DESKTOP_AD_CLICKED = 'desktop.ad_clicked',
  DESKTOP_INLINE_AD_SLOT_ELIGIBLE = 'desktop.inline_ad_slot_eligible',
  // Mock display-ad placements (common/src/ads/display-ads/telemetry.ts):
  // analytics ONLY. Every row carries mock_creative: true and billable: false;
  // nothing is served behind them, so no ad_impression / ledger row, view ack
  // or ads.impression_recorded / desktop.ad_shown is ever written for one.
  DISPLAY_AD_IMPRESSION = 'display_ads.impression',
  DISPLAY_AD_CLICK = 'display_ads.click',
  DISPLAY_AD_DISMISS = 'display_ads.dismiss',
  DISPLAY_AD_RESTORE = 'display_ads.restore',
  DISPLAY_AD_ACTION = 'display_ads.action',
  // Shutdown/crash lifecycle of harness CLI children: turns aborted at quit so
  // their CLIs terminate, orphans from a dead orchestrator reaped at launch,
  // and interrupted turns auto-resumed by recovery. Together these answer "how
  // often do users hit the orphaned-CLI zombie?" in the field.
  DESKTOP_SHUTDOWN_TURNS_ABORTED = 'desktop.shutdown_turns_aborted',
  DESKTOP_ORPHANS_REAPED = 'desktop.orphans_reaped',
  DESKTOP_WORKTREES_RECLAIMED = 'desktop.worktrees_reclaimed',
  DESKTOP_TURNS_RESURRECTED = 'desktop.turns_resurrected',
  // Passive stall detector: a turn produced no harness stream activity for the
  // configured window. Telemetry ONLY — the turn is not aborted. Join to
  // desktop.turn_completed to tell a recovered long-silent tool call from a
  // real hang, i.e. whether an *acting* watchdog is worth building.
  DESKTOP_TURN_STALLED = 'desktop.turn_stalled',
  // A turn that went quiet because it is PARKED on a background command, not
  // because anything is wrong. Verified against the real Claude Code CLI: a
  // background Bash wait emits no stream messages whatsoever for its entire
  // duration, so the stall detector cannot tell it apart from a hang by
  // listening. This event is what the detector reports instead, so a long wait
  // is still counted — and stays out of desktop.turn_stalled, which is meant to
  // mean "unexplained silence".
  DESKTOP_TURN_BACKGROUND_WAIT = 'desktop.turn_background_wait',
  // Saturation of the orchestrator's single event loop, one line per minute per
  // running app. That process serves the renderer bundle, every SSE stream, all
  // git work, agent turns, terminals and preview drives, so a stall anywhere
  // reads to the user as the whole app hanging. The same numbers ride on
  // `desktop.turn_completed`, which is what separates "the backend queued my
  // turn" from "my own orchestrator was pinned" — the question the 2026-07
  // "opening a new tab is incredibly slow" report could not be answered from
  // server-side timings alone.
  DESKTOP_EVENT_LOOP_HEALTH = 'desktop.event_loop_health',
  // Background lifecycle outcomes. Counts are bucketed and conflict changes
  // emit only on transitions, so periodic scans do not create cardinality or volume churn.
  DESKTOP_THREADS_AUTO_ARCHIVED = 'desktop.threads_auto_archived',
  DESKTOP_DELIVERY_CONFLICT_CHANGED = 'desktop.delivery_conflict_changed',
  // Desktop sibling of CLI_HELPER_PROCESS_FLOOD (same payload, same census).
  DESKTOP_HELPER_PROCESS_FLOOD = 'desktop.helper_process_flood',

  // Common
  FLUSH_FAILED = 'common.flush_failed',
}

export const HOME_HERO_DOWNLOAD_LOCATION = 'home_hero'

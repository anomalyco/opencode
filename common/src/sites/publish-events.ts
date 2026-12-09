/**
 * The Publish button's progress stream, shared by Desktop, Cloud and Web. Kept
 * apart from `publish.ts` (Node only) so renderers can import it.
 */
export type SitePublishStage = 'building' | 'deploying' | 'publishing'
/**
 * Why a publish failed, for analytics only (`failure_code` on `publish:failed`):
 * stable and closed, never the message. Older servers send none (`unknown`).
 */
export const SITE_PUBLISH_FAILURE_CODES = [
  /** The project is not one Publish supports, or its configuration is refused before deploying. */
  'precheck_failed',
  /** Installing dependencies or the build script failed, or produced no deployment. */
  'build_failed',
  /** The build hit its 15-minute limit, or the deployment did not settle in time. */
  'timeout',
  /** A Sites request was refused (create, inspect, storage, publication). */
  'deploy_rejected',
  /** Cloudflare rejected the uploaded deployment. */
  'cloudflare_rejected',
  /** Cloudflare could not start the built Worker (startup validation, 10021). */
  'cloudflare_startup_failed',
  /** Cloudflare rate limited the deployment (429). */
  'cloudflare_rate_limited',
  /** Cloudflare's outcome was not confirmed, or the request was interrupted. */
  'cloudflare_unconfirmed',
  /** Another chat of the project deployed there: the user is asked to replace it. */
  'other_chat_deploy',
  /** The Cloud chat's workspace could not be opened or used. */
  'workspace_unavailable',
  /** The browser could not reach Freebuff. */
  'network',
  /** The publish request was refused before it started (already publishing, invalid). */
  'refused',
  /** The stream ended without a result. */
  'stopped',
  /** The chat has no workspace yet (no first message). */
  'not_started',
  /** A Desktop too old to publish chats running on this computer. */
  'desktop_outdated',
  'unknown',
] as const
export type SitePublishFailureCode = (typeof SITE_PUBLISH_FAILURE_CODES)[number]
const FAILURE_CODES = new Set<string>(SITE_PUBLISH_FAILURE_CODES)
const REASON_TOKEN = /^[a-z0-9_]{1,64}$/

/** `prefix_part`, lower-cased to [a-z0-9_] and cut to 64: a `reason` token. */
export function sitePublishReasonToken(
  prefix: string,
  part: string | number,
): string | undefined {
  const token = `${prefix}_${part}`
    .toLowerCase()
    .replace(/[^a-z0-9_]+/g, '_')
    .slice(0, 64)
  return REASON_TOKEN.test(token) ? token : undefined
}
export type SitePublishResult =
  | {
      type: 'done'
      siteId: string
      environment: 'preview' | 'production'
      url: string
    }
  | {
      type: 'error'
      message: string
      /** Analytics only; absent from older servers and Desktops. */
      code?: SitePublishFailureCode
      /**
       * Analytics only: what refused it, when the server knows (a Sites error
       * code, Cloudflare's stage and code). A token, never the message.
       */
      reason?: string
      /**
       * The environment was last deployed from another chat of the project:
       * publishing again with `replaceChatId: chatId` replaces it.
       */
      replace?: SitePublishReplace
    }
export type SitePublishReplace = { chatId: string; chatTitle: string; url: string }
export type SitePublishEvent =
  | { type: 'stage'; stage: SitePublishStage }
  | SitePublishResult
  /** Keeps proxies from closing an idle stream during a long build. */
  | { type: 'heartbeat' }

export const SITE_PUBLISH_STAGE_LABELS: Record<SitePublishStage, string> = {
  building: 'Building…',
  deploying: 'Deploying…',
  publishing: 'Publishing…',
}

export const SITE_PUBLISH_HEARTBEAT_MS = 15_000

// The steps the preparation programs name in "… failed while <step>."
// (publish.ts, next-prepare.ts); Next.js's are reported with a `next_` prefix.
const PREPARATION_STEPS: Record<string, string> = {
  'checking the project': 'check_project',
  'installing dependencies': 'install',
  'running the build script': 'build_script',
  'collecting the website files': 'collect_files',
  'reading the Wrangler configuration': 'wrangler_config',
  'installing Wrangler': 'install_wrangler',
  'bundling the Worker with Wrangler': 'bundle_worker',
  'collecting the static assets': 'collect_assets',
  'installing the OpenNext adapter': 'install_adapter',
  'building Next.js for Workers': 'build',
  'preparing the Worker and public assets': 'prepare_assets',
  'validating and bundling the Worker with Wrangler': 'bundle_worker',
  'seeding the local preview cache': 'seed_cache',
}
// Publish's own fixed messages, by how each starts: its preparation hosts and
// programs, `publishSite`, the Desktop route and Electron's bridge.
const FAILURE_MESSAGES: [start: string, reason: string][] = [
  ['Publishing needs Node.js', 'no_node'],
  ['Next.js preparation needs Node.js', 'next_no_node'],
  ['OpenNext needs Node.js', 'next_node_too_old'],
  ['This project installs with Bun, but Bun was not found', 'no_bun'],
  ['Publishing was cancelled or the build exceeded', 'build_time_limit'],
  ['Next.js preparation was cancelled or exceeded', 'next_time_limit'],
  ['Could not send the site preparation program', 'program_not_sent'],
  ['Could not send the Next.js preparation program', 'next_program_not_sent'],
  ['The site build failed.', 'no_result'],
  ['The site build did not finish.', 'no_result'],
  ['Next.js preparation failed.', 'next_no_result'],
  ['Freebuff could not find a supported website', 'unsupported_project'],
  ['This OpenNext adapter supports Next.js', 'next_version_unsupported'],
  ['Use npm, Bun, pnpm or Yarn', 'unsupported_package_manager'],
  ['freebuff-sites-build already contains files', 'build_folder_taken'],
  ['The build did not produce dist/index.html', 'no_dist_index'],
  ['The build produced no website files', 'no_site_files'],
  ['A site may contain at most 20,000 files', 'too_many_files'],
  ['This Worker uses ', 'worker_unsupported_bindings'],
  ['This Worker sets Wrangler vars', 'worker_vars'],
  ['Freebuff Sites does not support the compatibility flags', 'worker_compat_flags'],
  ['The build did not produce a deployment.', 'no_manifest'],
  ['The deployment is still running.', 'deploy_time_limit'],
  ['Publishing failed. Try again, or ask the agent to publish.', 'exception'],
  ['Publishing stopped before it finished.', 'stream_ended'],
  ['This chat is already publishing.', 'already_publishing'],
  ['This chat’s workspace is unavailable.', 'workspace_unavailable'],
  ['Sites is unavailable.', 'sites_unavailable'],
  ['Publishing is unavailable', 'publishing_unavailable'],
  ['Invalid publish request', 'invalid_request'],
  ['Workspace closed during the request', 'workspace_closed'],
  ['The workspace sign-in could not be verified', 'workspace_sign_in'],
  ['The workspace account changed', 'workspace_account_changed'],
]

/**
 * Which step or check a failed publish names, for analytics only
 * (`failure_reason` on `publish:failed`), never the message itself: one of
 * Publish's own fixed messages above, else `other` (a Sites refusal's or
 * Cloudflare's text, or a message this list does not know yet). Unlike
 * `code`, it also reaches the page from Desktops whose Electron drops the code.
 */
export function sitePublishFailureReason(message: string): string {
  // ipcRenderer.invoke's wrapper around an error Electron's handler threw.
  const text = message.replace(/^Error invoking remote method '[^']*': (?:Error: )?/, '')
  const step = /^(Publishing|Next\.js preparation) failed while (.+?)\. Inspect /.exec(text)
  if (step)
    return `${step[1] === 'Publishing' ? '' : 'next_'}failed_${PREPARATION_STEPS[step[2]!] ?? 'other_step'}`
  return FAILURE_MESSAGES.find(([start]) => text.startsWith(start))?.[1] ?? 'other'
}

/** Failures the project's own code causes, which the agent can change. */
const AUTO_FIXABLE_CODES = new Set<SitePublishFailureCode>([
  'build_failed',
  'precheck_failed',
  'cloudflare_startup_failed',
])
/** Of those, the ones the project cannot fix: the computer or workspace lacks a runtime, or a limit. */
const NOT_THE_PROJECT = new Set([
  'no_node',
  'next_no_node',
  'next_node_too_old',
  'no_bun',
  'build_time_limit',
  'next_time_limit',
  'program_not_sent',
  'next_program_not_sent',
])

/**
 * Whether a failed Publish press is the project's own build or startup failing
 * in a way the agent can fix in the code, so the button asks the agent once
 * and publishes again (useSitePublish `autoFix`). Never a refusal, a limit, a
 * missing runtime or another chat's deploy.
 */
export function sitePublishAutoFixable(result: SitePublishResult): boolean {
  if (result.type !== 'error' || result.replace || !result.code) return false
  if (!AUTO_FIXABLE_CODES.has(result.code)) return false
  return !NOT_THE_PROJECT.has(
    result.reason ?? sitePublishFailureReason(result.message),
  )
}

/**
 * A project's name as Publish's site name: trimmed and cut to the 80 UTF-16
 * units `sites_create` and every Publish route accept (installed Desktops'
 * Electron included), never inside a character. Projects allow 100.
 */
export function sitePublishName(
  name: string | null | undefined,
): string | undefined {
  let cut = name?.trim().slice(0, 80) ?? ''
  if (/[\uD800-\uDBFF]$/.test(cut)) cut = cut.slice(0, -1)
  return cut.trim() || undefined
}
const STOPPED: SitePublishResult = {
  type: 'error',
  code: 'stopped',
  message:
    'Publishing stopped before it finished. Check deployment activity in Manage site, then try again.',
}

/** One NDJSON line per event; the stream ends after `done` or `error`. */
export function sitePublishResponse(
  run: (
    onEvent: (event: SitePublishEvent) => void,
    signal: AbortSignal,
  ) => Promise<unknown>,
  signal: AbortSignal,
): Response {
  const encoder = new TextEncoder()
  const cancelled = new AbortController()
  const stop = AbortSignal.any([signal, cancelled.signal])
  const stream = new ReadableStream<Uint8Array>({
    start(sink) {
      let open = true
      const write = (event: SitePublishEvent) => {
        if (!open) return
        try {
          sink.enqueue(encoder.encode(JSON.stringify(event) + '\n'))
        } catch {
          open = false
        }
      }
      const beat = setInterval(
        () => write({ type: 'heartbeat' }),
        SITE_PUBLISH_HEARTBEAT_MS,
      )
      void run(write, stop)
        .catch(() =>
          write({
            type: 'error',
            code: 'unknown',
            message: 'Publishing failed. Try again.',
          }),
        )
        .finally(() => {
          clearInterval(beat)
          if (!open) return
          open = false
          try {
            sink.close()
          } catch {
            /* Already cancelled. */
          }
        })
    },
    cancel() {
      cancelled.abort()
    },
  })
  return new Response(stream, {
    headers: {
      'Content-Type': 'application/x-ndjson',
      'Cache-Control': 'private, no-store',
      'X-Accel-Buffering': 'no',
    },
  })
}

function parseEvent(line: string): SitePublishEvent | null {
  try {
    const value = JSON.parse(line) as SitePublishEvent
    if (value.type === 'stage' && value.stage in SITE_PUBLISH_STAGE_LABELS)
      return value
    if (
      value.type === 'done' &&
      typeof value.siteId === 'string' &&
      typeof value.url === 'string' &&
      ['preview', 'production'].includes(value.environment)
    )
      return value
    if (value.type === 'error' && typeof value.message === 'string') {
      const replace = value.replace
      return {
        type: 'error',
        message: value.message.slice(0, 4096),
        ...(typeof value.code === 'string' && FAILURE_CODES.has(value.code)
          ? { code: value.code }
          : {}),
        ...(typeof value.reason === 'string' && REASON_TOKEN.test(value.reason)
          ? { reason: value.reason }
          : {}),
        ...(replace &&
        typeof replace.chatId === 'string' &&
        typeof replace.chatTitle === 'string' &&
        typeof replace.url === 'string'
          ? {
              replace: {
                chatId: replace.chatId.slice(0, 160),
                chatTitle: replace.chatTitle.slice(0, 200),
                url: replace.url.slice(0, 2048),
              },
            }
          : {}),
      }
    }
    if (value.type === 'heartbeat') return value
  } catch {
    /* A partial or foreign line is not an event. */
  }
  return null
}

/** Reads a publish stream to its result; a refused request is an error result. */
export async function readSitePublishStream(
  response: Response,
  onEvent: (event: SitePublishEvent) => void = () => {},
): Promise<SitePublishResult> {
  if (
    !response.ok ||
    !response.body ||
    !response.headers.get('content-type')?.includes('application/x-ndjson')
  ) {
    const body = (await response.json().catch(() => null)) as {
      error?: unknown
      message?: unknown
    } | null
    const message =
      typeof body?.message === 'string'
        ? body.message
        : typeof body?.error === 'string'
          ? body.error
          : 'Could not start publishing.'
    return { type: 'error', code: 'refused', message }
  }
  const reader = response.body.pipeThrough(new TextDecoderStream()).getReader()
  let buffer = ''
  let result: SitePublishResult | null = null
  try {
    while (!result) {
      const { done, value } = await reader.read()
      if (done) break
      buffer += value
      const lines = buffer.split('\n')
      buffer = lines.pop() ?? ''
      for (const line of lines) {
        const event = line.trim() ? parseEvent(line) : null
        if (!event) continue
        onEvent(event)
        if (event.type === 'done' || event.type === 'error') {
          result = event
          break
        }
      }
    }
  } catch {
    return STOPPED
  } finally {
    reader.cancel().catch(() => {})
  }
  return result ?? STOPPED
}

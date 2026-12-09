import { AsyncLocalStorage } from 'node:async_hooks'
import { z } from 'zod/v4'
import {
  isSiteAssetConfig,
  sha256Hex,
  SITE_FILE_CHANGED_MESSAGE,
  siteUploadChunks,
  type SiteAssetEntry,
} from './assets'
import {
  bundleSiteFiles,
  readSiteFiles,
  readSiteSecret,
  type SiteBundle,
} from './local-files'
import { prepareNextSite } from './next-prepare'
import { prepareRealtimeSite } from './realtime-prepare'
import { SITE_ARGS } from './tools'

import { SitesClientError } from './errors'
export { SitesClientError } from './errors'
// The SAME objects the tools publish as their input schemas, so a constraint
// cannot be enforced here without the model being shown it. See `SITE_ARGS`.
const uuid = SITE_ARGS.siteId
const environment = SITE_ARGS.environment
const key = SITE_ARGS.requestId
const name = SITE_ARGS.bindingName
const target = z.object({ siteId: uuid, environment })
const invalid = (message: string) =>
  new SitesClientError(400, 'invalid_site_request', message)

/**
 * Parse ONE argument, keeping its name on the issue.
 *
 * `schema.parse(args.name)` produces an issue with an empty path, so a refusal
 * could only ever name the failing CHECK and not the argument — the half of
 * this that a model cannot work around.
 */
function field<T>(schema: z.ZodType<T>, argName: string, value: unknown): T {
  return z.object({ [argName]: schema }).parse({ [argName]: value })[
    argName
  ] as T
}

/**
 * Name the arguments a Zod check rejected, and nothing else.
 *
 * The opaque fallback below exists because a filesystem or validator error may
 * carry file contents or a secret value. A Zod issue cannot: this reports only
 * the argument's path and the kind of check that failed, never the value that
 * failed it and never the issue's own message (`invalid_value` carries the
 * received literal). Without this an argument the model can fix reads as
 * "check arguments and workspace files", so it retries the same call.
 */
function rejectedArguments(error: z.ZodError): string {
  const named = [
    ...new Set(
      error.issues.flatMap((issue) => {
        const path = issue.path.map(String).join('.')
        // An extra argument's issue sits on the object itself; its NAME (a key
        // the model chose, never a value) is what it has to drop.
        if (issue.code === 'unrecognized_keys')
          return issue.keys.map(
            (key) =>
              `${path ? `${path}.` : ''}${key.slice(0, 64)} (unrecognized_keys)`,
          )
        return [`${path || 'the arguments object'} (${issue.code})`]
      }),
    ),
  ]
  return named.length > 0
    ? `Sites rejected these arguments: ${named.join(', ')}. Read the tool's input schema and send values that match it.`
    : 'Could not prepare the Sites request. Check arguments and workspace files.'
}

/**
 * Run workspace preparation (bundling, reading a secret file, a framework
 * build) so that a Zod failure INSIDE it is never reported as a bad argument.
 *
 * Cloud's bundler parsed its VM script's refusal as `undefined`, and the
 * root-level issue read as "Sites rejected these arguments: invalid_type", so
 * models and people kept retrying an argument-perfect call (2026-11).
 */
async function preparing<T>(
  work: () => Promise<T>,
  message = 'Could not read the site files in this workspace. Rebuild the site, then check the deploy manifest and the files it lists.',
): Promise<T> {
  try {
    return await work()
  } catch (error) {
    if (error instanceof z.ZodError) throw invalid(message)
    throw error
  }
}
/**
 * A deploy whose static files total at most this is sent whole, in one body,
 * as before uploads existed: one Cloudflare upload session, none extra.
 * Larger sites check which files hosting lacks and upload only those.
 */
export const SITE_WHOLE_DEPLOY_BYTES = 8 * 1024 * 1024
/** Upload attempts per request, for a busy, rate-limited or dropped one. */
const UPLOAD_ATTEMPTS = 4
const UPLOAD_RETRY_MS = [2_000, 5_000, 15_000]
/** A rate-limit wait longer than this fails the deploy instead. */
const MAX_UPLOAD_WAIT_MS = 60_000
/** Transient upstream statuses safe to retry once on idempotent GET reads. */
const TRANSIENT_GET_STATUSES = new Set([502, 503, 504])
const DEFAULT_GET_RETRY_DELAY_MS = 300
/**
 * Server 503 error codes rejected before any route or provider write starts.
 * Retrying them preserves the caller's Idempotency-Key without risking double
 * mutations.
 */
const PRE_MUTATION_RETRY_DELAYS_MS: Record<string, readonly number[]> = {
  sites_usage_unavailable: [2_000],
  sites_busy: [1_000, 3_000],
}

function callerAbortError(signal: AbortSignal): Error {
  return signal.reason instanceof Error
    ? signal.reason
    : new DOMException('The operation was aborted.', 'AbortError')
}

function waitForRetry(ms: number, signal?: AbortSignal): Promise<void> {
  if (ms <= 0) {
    if (signal?.aborted) return Promise.reject(signal.reason)
    return Promise.resolve()
  }
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(signal.reason)
      return
    }
    const onAbort = () => {
      clearTimeout(timer)
      reject(signal?.reason)
    }
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort)
      resolve()
    }, ms)
    signal?.addEventListener('abort', onAbort, { once: true })
  })
}
const planSchema = z.object({
  missing: z.array(z.string()),
  inline: z.array(z.string()),
})
const IDEMPOTENT_TOOLS = new Set([
  'sites_deploy',
  'sites_add_storage',
  'sites_set_secret',
  'sites_set_published',
])

/** Attribution sent with every request; a Cloud chat also names itself. */
export type SiteRequestContext = {
  originProjectId: string
  originProjectType: 'local' | 'cloud'
  originChatId?: string
}

export class SitesClient {
  private context = new AsyncLocalStorage<SiteRequestContext>()
  constructor(
    private options: {
      getToken: () => string | null | undefined
      originApp: 'desktop' | 'web'
      files?: {
        bundle: typeof bundleSiteFiles
        read: typeof readSiteFiles
        secret: typeof readSiteSecret
      }
      prepareNext?: typeof prepareNextSite
      prepareRealtime?: typeof prepareRealtimeSite
      host: string
      fetcher?: (url: string, init: RequestInit) => Promise<Response>
      getRetryDelayMs?: number
      preMutationRetryDelayMs?: number
    },
  ) {}
  async request(
    path: string,
    method = 'GET',
    body?: unknown,
    idempotencyKey?: string,
    signal?: AbortSignal,
    timeoutMs = 120_000,
  ): Promise<unknown> {
    const token = this.options.getToken()
    if (!token)
      throw new SitesClientError(
        401,
        'sites_sign_in_required',
        'Sign in to Freebuff to view and deploy sites.',
      )
    if (signal?.aborted) throw callerAbortError(signal)
    const canRetryGet = method === 'GET'
    const retryDelayMs =
      this.options.getRetryDelayMs ?? DEFAULT_GET_RETRY_DELAY_MS
    // All callers construct a relative path from validated ids; no redirects may receive the bearer.
    for (let attempt = 0; ; attempt++) {
      let response: Response
      try {
        response = await (this.options.fetcher ?? fetch)(
          `${this.options.host}/api/v1/sites${path}`,
          {
            method,
            redirect: 'error',
            signal: AbortSignal.any([
              AbortSignal.timeout(timeoutMs),
              ...(signal ? [signal] : []),
            ]),
            headers: {
              Authorization: `Bearer ${token}`,
              'Content-Type': 'application/json',
              'X-Freebuff-Product-Context': JSON.stringify({
                originApp: this.options.originApp,
                ...this.context.getStore(),
              }),
              ...(idempotencyKey ? { 'Idempotency-Key': idempotencyKey } : {}),
            },
            body: body === undefined ? undefined : JSON.stringify(body),
          },
        )
      } catch (error) {
        if (signal?.aborted) throw callerAbortError(signal)
        const isTimeout = error instanceof Error && error.name === 'TimeoutError'
        if (canRetryGet && attempt === 0 && !isTimeout) {
          try {
            await waitForRetry(retryDelayMs, signal)
            continue
          } catch {
            if (signal?.aborted) throw callerAbortError(signal)
          }
        }
        throw new SitesClientError(
          502,
          'sites_connection_failed',
          'Couldn’t reach Sites. Check your connection and try again.',
        )
      }
      if (
        !response.ok &&
        canRetryGet &&
        attempt === 0 &&
        !signal?.aborted &&
        TRANSIENT_GET_STATUSES.has(response.status)
      ) {
        await response.body?.cancel().catch(() => {})
        try {
          await waitForRetry(retryDelayMs, signal)
          continue
        } catch {
          if (signal?.aborted) throw callerAbortError(signal)
          throw new SitesClientError(
            502,
            'sites_connection_failed',
            'Couldn’t reach Sites. Check your connection and try again.',
          )
        }
      }
      let data: {
        message?: string
        error?: string
        operation?: unknown
      }
      try {
        data = (await response.json()) as {
          message?: string
          error?: string
          operation?: unknown
        }
      } catch {
        if (signal?.aborted) throw callerAbortError(signal)
        if (response.ok) {
          if (canRetryGet && attempt === 0) {
            try {
              await waitForRetry(retryDelayMs, signal)
              continue
            } catch {
              if (signal?.aborted) throw callerAbortError(signal)
            }
          }
          throw new SitesClientError(
            502,
            'sites_connection_failed',
            'Couldn’t reach Sites. Check your connection and try again.',
          )
        }
        data = {}
      }
      if (!response.ok && !data.operation) {
        const retryAfter = Number(response.headers.get('retry-after'))
        const retryAfterMs =
          Number.isFinite(retryAfter) && retryAfter > 0
            ? retryAfter * 1000
            : undefined
        // Pre-mutation 503s rejected before any route or provider write starts.
        const preMutationDelays =
          !canRetryGet &&
          !path.endsWith('/assets/upload') &&
          response.status === 503 &&
          typeof data.error === 'string'
            ? PRE_MUTATION_RETRY_DELAYS_MS[data.error]
            : undefined
        if (
          preMutationDelays &&
          attempt < preMutationDelays.length &&
          !signal?.aborted &&
          (retryAfterMs === undefined || retryAfterMs <= MAX_UPLOAD_WAIT_MS)
        ) {
          const waitMs =
            this.options.preMutationRetryDelayMs ??
            retryAfterMs ??
            preMutationDelays[attempt]!
          try {
            await waitForRetry(waitMs, signal)
            continue
          } catch {
            if (signal?.aborted) throw callerAbortError(signal)
            throw new SitesClientError(
              502,
              'sites_connection_failed',
              'Couldn’t reach Sites. Check your connection and try again.',
            )
          }
        }
        const knownErrors: Record<string, string> = {
          // The server's text for a limit names the plan and, on the free
          // plan, the upgrade link; these are for an older server.
          sites_usage_limit:
            data.message ??
            'Your sites have reached a hosting allowance and are paused. Open Sites to view usage and reset dates. Your data is preserved.',
          sites_usage_unavailable:
            'Hosting usage is being checked. Try again shortly.',
          project_limit:
            data.message ??
            'Your saved Sites limit has been reached. Delete an unused site to create another.',
          published_site_limit:
            data.message ??
            'Your free hosting allowance includes 20 published sites. Unpublish every published environment of one site to publish another. Your saved sites and data are preserved.',
          binding_limit:
            'Each site environment includes one database and one storage bucket. Reuse the existing binding.',
          variable_limit:
            'This project has reached its limit of 25 environment variables across Preview and Production. Replace or delete an existing variable.',
          deploy_required: 'Deploy this environment first.',
          site_content_refused:
            data.message ??
            'This site was not published because it appears to break the Freebuff hosting rules. If you think this is a mistake, contact support@freebuff.com.',
          site_taken_down:
            data.message ??
            'This site was taken down because it breaks the Freebuff hosting rules, so it can no longer be published or deployed. If you think this is a mistake, contact support@freebuff.com.',
          binding_exists:
            'That name is already used by a database or storage binding.',
          secret_not_found: 'This variable no longer exists. Refresh the list.',
          // The server's refusal says which operation holds the environment and
          // what to do: wait for it, retry in so many minutes, or ask support.
          environment_busy:
            data.message ??
            'An operation is still running, or an earlier one ended without Cloudflare confirming it. Try again in 10 minutes. If this keeps happening, contact support@freebuff.com.',
          site_deletion_needs_reconciliation:
            data.message ??
            'An earlier operation on this site never reported its result, so deletion is held until it is reconciled. Contact support@freebuff.com to have the site removed.',
          site_deleting: 'This site is being deleted.',
          subdomain_taken: 'This subdomain is already taken. Try another name.',
          subdomain_unavailable: "That name isn't available. Choose a different domain.",
          invalid_subdomain: data.message ?? 'Use 1–63 letters, numbers or hyphens. Start and end with a letter or number. Some names are reserved.',
          production_subdomain_only: 'Switch to Production to customize your Freebuff address.',
          invalid_domain: 'Enter a subdomain such as www.example.com, without a URL or path. Root domains and platform domains are not supported.',
          domain_claimed: 'This domain is already connected or being verified. Remove it from the other site or contact support to recover access.',
          domain_limit: 'Remove the existing domain before connecting another.',
          domain_not_ready: 'Wait for DNS and HTTPS verification before making this domain primary.',
          domain_dns_unavailable: 'DNS could not be checked. Try again shortly.',
          domain_dns_changed: 'Restore the active domain’s DNS or remove it to return to the Freebuff URL.',
          domain_reconciliation_required: 'A provider registration needs reconciliation. Contact support before retrying.',
          domains_not_configured: 'Custom-domain hosting is not configured for this deployment.',
          // Our own limit refusals name the limit; they carry no request value.
          site_too_large: data.message ?? 'This site is over a hosting size limit.',
          sites_upload_rate_limited:
            data.message ?? 'Too many site file uploads. Try again shortly.',
          site_files_not_inline:
            data.message ?? 'Update Freebuff, then deploy again.',
          sites_busy: 'Sites is busy. Try again shortly.',
          opennext_manifest_required:
            'This environment uses Next.js caching. Run sites_prepare_next and deploy the OpenNext manifest it writes.',
          opennext_binding_conflict:
            'An existing resource uses a reserved Next.js binding name. Rename it before deploying Next.js.',
          opennext_cache_missing:
            'The Next.js cache bucket must be provisioned before deployment.',
          opennext_serving_not_configured:
            'Next.js hosting is not configured for this Sites domain.',
          realtime_binding_conflict:
            'An existing resource uses the reserved realtime binding. Rename it before deployment.',
          realtime_serving_not_configured:
            'Realtime hosting is not configured for this Sites domain.',
          realtime_dispatcher_not_ready:
            'Realtime routing is being set up. Try again shortly.',
          auth_binding_conflict:
            'A reserved auth variable is already used by a storage or secret binding.',
          auth_client_disabled:
            'The auth client is disabled. Re-enable it through auth management before deploying.',
          auth_issuer_changed:
            'The saved auth issuer differs from this backend. Restore the original issuer before deploying.',
          auth_registration_changed:
            'Auth registration was removed, disabled, or its callback changed. Enable auth again before deploying.',
          site_auth_disabled: 'This environment does not use Freebuff Auth.',
          sites_auth_not_configured: 'Sites auth is not configured on this backend.',
          operation_limit:
            'This environment reached the daily Sites mutation limit (100 per day). Try again tomorrow.',
          idempotency_conflict:
            'This project id or request id was already used with different parameters.',
          project_id_unavailable: 'Choose a different site id.',
          production_domain_only:
            'Custom domains connect to Production. Preview keeps its Freebuff URL.',
          domain_removing:
            'Domain removal is already in progress. Retry removal instead.',
          domain_switching:
            'Domain configuration is changing. Try again shortly.',
          domain_provider_changed:
            'The domain provider registration changed. Contact support@freebuff.com.',
          asset_config_not_inline:
            'Send asset headers and redirects inline with the deployment.',
          asset_config_too_large:
            'Asset headers and redirects must each be at most 128 KiB.',
          invalid_asset_config:
            'Asset headers and redirects must be valid UTF-8 text.',
          body_too_large: 'Request body exceeds the Sites limit.',
          account_suspended: 'Your account is suspended.',
          account_deleting: 'Account deletion is in progress.',
        }
        const messages: Record<number, string> = {
          401: 'Sign in to Freebuff to use Sites.',
          403: 'Your account cannot access Sites.',
          404: 'Sites is not enabled on this backend, or this site was not found.',
          409: 'The environment is busy or the request conflicts with an earlier operation.',
          429: 'Sites usage limit reached. Try again later.',
          502: 'Sites is temporarily unavailable. Try again shortly.',
          503: 'Sites is not configured or is temporarily busy.',
          504: 'Sites timed out. Try again shortly.',
        }
        throw new SitesClientError(
          response.status,
          'sites_request_failed',
          knownErrors[data.error ?? ''] ??
            messages[response.status] ??
            'The Sites request failed. Check the deployment manifest and operation status.',
          typeof data.error === 'string' ? data.error : undefined,
          retryAfterMs,
        )
      }
      return data
    }
  }
  async setSubdomain(siteId: string, env: string, raw: unknown, requestId: string) {
    const input = z.strictObject({ subdomain: z.string().min(1).max(100) }).safeParse(raw)
    if (!uuid.safeParse(siteId).success || !environment.safeParse(env).success || !key.safeParse(requestId).success || !input.success) throw invalid('Invalid subdomain request.')
    return this.request(`/${siteId}/environments/${env}/subdomain`, 'POST', input.data, requestId)
  }
  async domainAction(siteId: string, env: string, raw: unknown, requestId: string) {
    const input = z.discriminatedUnion('action', [
      z.strictObject({ action: z.literal('connect'), hostname: z.string().min(1).max(253) }),
      z.strictObject({ action: z.enum(['verify', 'primary', 'remove']), domainId: uuid }),
    ]).safeParse(raw)
    if (!uuid.safeParse(siteId).success || !environment.safeParse(env).success || !key.safeParse(requestId).success || !input.success) throw invalid('Invalid domain request.')
    return this.request(`/${siteId}/environments/${env}/domains`, 'POST', input.data, requestId)
  }
  async setPublished(
    siteId: string,
    env: string,
    published: boolean,
    requestId: string,
    signal?: AbortSignal,
  ) {
    try {
      uuid.parse(siteId)
      environment.parse(env)
      key.parse(requestId)
      z.boolean().parse(published)
    } catch {
      throw invalid('Use a valid site, environment and request id.')
    }
    return this.request(
      `/${siteId}/environments/${env}/publication`,
      published ? 'PUT' : 'DELETE',
      undefined,
      requestId,
      signal,
    )
  }
  async deleteSite(siteId: string) {
    if (!uuid.safeParse(siteId).success) throw invalid('Use a valid site id.')
    return this.request(`/${siteId}`, 'DELETE')
  }
  async writeSecret(
    siteId: string,
    env: string,
    binding: string,
    method: 'PUT' | 'DELETE',
    raw: unknown,
    requestId: string,
  ) {
    try {
      uuid.parse(siteId)
      environment.parse(env)
      name.parse(binding)
      key.parse(requestId)
      const input =
        method === 'PUT'
          ? z
              .strictObject({
                value: z
                  .string()
                  .min(1)
                  .max(5120)
                  .refine((value) => Buffer.byteLength(value, 'utf8') <= 5120),
              })
              .parse(raw)
          : undefined
      return await this.request(
        `/${siteId}/environments/${env}/secrets/${binding}`,
        method,
        input,
        requestId,
      )
    } catch (error) {
      if (error instanceof SitesClientError) throw error
      throw invalid(
        'Use an uppercase variable name and a non-empty value of at most 5 KB. Platform binding names are reserved.',
      )
    }
  }
  async read(
    parts: string[],
    query = new URLSearchParams(),
    signal?: AbortSignal,
  ) {
    if (parts.length === 0)
      return this.request('', 'GET', undefined, undefined, signal)
    uuid.parse(parts[0])
    if (parts.length === 1)
      return this.request('/' + parts[0], 'GET', undefined, undefined, signal)
    if (parts[1] !== 'environments') throw invalid('Unknown Sites path.')
    environment.parse(parts[2])
    const suffix = parts.slice(3)
    if (
      !(
        suffix.length === 0 ||
        (suffix.length === 1 &&
          ['operations', 'analytics', 'domains', 'subdomain'].includes(suffix[0])) ||
        (suffix.length === 2 &&
          suffix[0] === 'auth' &&
          ['analytics', 'users'].includes(suffix[1])) ||
        (suffix.length === 2 &&
          suffix[0] === 'operations' &&
          uuid.safeParse(suffix[1]).success) ||
        (suffix.length === 3 &&
          suffix[0] === 'storage' &&
          name.safeParse(suffix[1]).success &&
          ['tables', 'rows', 'objects'].includes(suffix[2]))
      )
    )
      throw invalid('Unknown Sites path.')
    const search = new URLSearchParams()
    for (const field of ['table', 'offset', 'cursor', 'q', 'days', 'name']) {
      const value = query.get(field)
      if (value !== null && value.length <= 2000) search.set(field, value)
    }
    return this.request(
      '/' +
        parts.map(encodeURIComponent).join('/') +
        (search.size ? '?' + search : ''),
      'GET',
      undefined,
      undefined,
      signal,
    )
  }
  /** Reads static files by asset path and checks each against its hash. */
  private async readAssets(
    cwd: string,
    bundle: SiteBundle,
    assets: readonly SiteAssetEntry[],
  ) {
    const files = []
    for (const chunk of siteUploadChunks(assets)) {
      const read = await preparing(() =>
        (this.options.files?.read ?? readSiteFiles)(
          cwd,
          bundle.assetsDirectory!,
          chunk.map((asset) => asset.path),
        ),
      )
      for (const [i, asset] of chunk.entries()) {
        const file = read[i]
        if (
          file?.path !== asset.path ||
          sha256Hex(Buffer.from(file.contentBase64, 'base64')) !== asset.hash
        )
          throw invalid(SITE_FILE_CHANGED_MESSAGE)
      }
      files.push(read)
    }
    return files
  }
  /** One upload request, retried while Sites is busy or briefly rate-limited. */
  private async uploadChunk(
    path: string,
    files: { path: string; contentBase64: string }[],
    signal?: AbortSignal,
  ) {
    for (let attempt = 1; ; attempt++) {
      try {
        // A 16 MiB request on a slow uplink takes minutes.
        return await this.request(
          path + '/assets/upload',
          'POST',
          { files },
          undefined,
          signal,
          5 * 60_000,
        )
      } catch (error) {
        signal?.throwIfAborted()
        if (
          !(error instanceof SitesClientError) ||
          attempt >= UPLOAD_ATTEMPTS ||
          !(
            [429, 502, 503].includes(error.status) &&
            (error.retryAfterMs ?? 0) <= MAX_UPLOAD_WAIT_MS
          )
        )
          throw error
        const wait = error.retryAfterMs ?? UPLOAD_RETRY_MS[attempt - 1]
        await new Promise<void>((resolve, reject) => {
          const abort = () => {
            clearTimeout(timer)
            reject(signal!.reason)
          }
          const timer = setTimeout(() => {
            signal?.removeEventListener('abort', abort)
            resolve()
          }, wait)
          signal?.addEventListener('abort', abort, { once: true })
        })
      }
    }
  }
  /**
   * The deployment body for a bundle. A small site is sent whole. A larger one
   * asks which files hosting lacks, uploads only those, and is deployed by
   * hash, carrying inline only the files the server asks for (asset rules,
   * and the pages and scripts its content check reads).
   */
  private async stageAssets(
    path: string,
    cwd: string,
    bundle: SiteBundle,
    signal?: AbortSignal,
  ) {
    const deployment = bundle.deployment
    const hashed = (deployment.assets ?? []).flatMap((asset) =>
      asset.hash !== undefined && asset.size !== undefined
        ? [{ path: asset.path, hash: asset.hash, size: asset.size }]
        : [],
    )
    if (!hashed.length || bundle.assetsDirectory === undefined)
      return deployment
    const inlineAll = async () => {
      const read = new Map(
        (await this.readAssets(cwd, bundle, hashed))
          .flat()
          .map((file) => [file.path, file.contentBase64]),
      )
      return {
        ...deployment,
        assets: deployment.assets!.map((asset) => {
          const contentBase64 = read.get(asset.path)
          return contentBase64 === undefined
            ? asset
            : { path: asset.path, contentBase64 }
        }),
      }
    }
    if (
      hashed.reduce((sum, asset) => sum + asset.size, 0) <=
      SITE_WHOLE_DEPLOY_BYTES
    )
      return inlineAll()
    let plan: z.infer<typeof planSchema>
    try {
      plan = planSchema.parse(
        await this.request(
          path + '/assets',
          'POST',
          { assets: hashed },
          undefined,
          signal,
        ),
      )
    } catch (error) {
      // A backend from before uploads: send the site whole, as it expects.
      if (
        error instanceof SitesClientError &&
        error.serverCode === 'route_not_found'
      )
        return inlineAll()
      throw error
    }
    const byPath = new Map(hashed.map((asset) => [asset.path, asset]))
    const listed = (paths: string[]) =>
      paths.flatMap((assetPath) => {
        const asset = byPath.get(assetPath)
        if (!asset && !isSiteAssetConfig(assetPath))
          throw invalid('Sites asked for a file this deployment does not have.')
        return asset ? [asset] : []
      })
    for (const chunk of siteUploadChunks(listed(plan.missing))) {
      const [files] = await this.readAssets(cwd, bundle, chunk)
      await this.uploadChunk(path, files, signal)
    }
    const inline = new Map(
      (await this.readAssets(cwd, bundle, listed(plan.inline)))
        .flat()
        .map((file) => [file.path, file.contentBase64]),
    )
    return {
      ...deployment,
      assets: deployment.assets!.map((asset) => {
        const contentBase64 = inline.get(asset.path)
        return contentBase64 === undefined ? asset : { ...asset, contentBase64 }
      }),
    }
  }
  async runToolWithContext(
    tool: string,
    raw: unknown,
    cwd: string,
    mode: string,
    signal?: AbortSignal,
    context?: SiteRequestContext,
  ) {
    const run = () => this.runTool(tool, raw, cwd, mode, signal)
    return context ? this.context.run(context, run) : run()
  }
  private async runTool(
    tool: string,
    raw: unknown,
    cwd: string,
    mode: string,
    signal?: AbortSignal,
  ) {
    try {
      if (mode === 'plan' && !['sites_list', 'sites_inspect'].includes(tool))
        throw invalid('Sites mutations are unavailable in plan mode.')
      if (tool === 'sites_list')
        return await this.request('', 'GET', undefined, undefined, signal)
      if (tool === 'sites_prepare_realtime') {
        const args = z
          .object({ projectDirectory: SITE_ARGS.workspacePath.optional() })
          .strict()
          .parse(raw)
        return await preparing(() =>
          (this.options.prepareRealtime ?? prepareRealtimeSite)(
            cwd,
            args.projectDirectory ?? '.',
            signal,
          ),
        )
      }
      if (tool === 'sites_prepare_next') {
        const args = z
          .object({
            projectDirectory: SITE_ARGS.workspacePath.optional(),
            realtime: z.literal(true).optional(),
          })
          .strict()
          .parse(raw)
        const prepare = this.options.prepareNext ?? prepareNextSite
        return await preparing(() =>
          args.realtime
            ? prepare(cwd, args.projectDirectory ?? '.', signal, {
                realtime: true,
              })
            : prepare(cwd, args.projectDirectory ?? '.', signal),
        )
      }
      if (tool === 'sites_create') {
        const args = z
          .object({ siteId: uuid, name: z.string().min(1).max(80) })
          .strict()
          .parse(raw)
        return await this.request(
          '',
          'POST',
          { id: args.siteId, name: args.name },
          undefined,
          signal,
        )
      }
      const args = target.passthrough().parse(raw)
      const path = `/${args.siteId}/environments/${args.environment}`
      if (tool === 'sites_set_published') {
        const input = target
          .extend({ published: z.boolean(), requestId: key })
          .strict()
          .parse(raw)
        return await this.setPublished(
          input.siteId,
          input.environment,
          input.published,
          input.requestId,
          signal,
        )
      }
      if (tool === 'sites_inspect') {
        const [environment, activity] = await Promise.all([
          this.request(path, 'GET', undefined, undefined, signal),
          this.request(
            path + '/operations',
            'GET',
            undefined,
            undefined,
            signal,
          ),
        ])
        return { environment, activity }
      }
      if (tool === 'sites_enable_auth') {
        const input = target
          .extend({ localOrigin: z.string().url().optional() })
          .strict()
          .parse(raw)
        return await this.request(
          path + '/auth',
          'POST',
          { localOrigin: input.localOrigin },
          undefined,
          signal,
        )
      }
      const requestId = field(key, 'requestId', args.requestId)
      if (tool === 'sites_deploy') {
        const manifestPath = field(
          SITE_ARGS.workspacePath,
          'manifestPath',
          args.manifestPath,
        )
        const bundle = await preparing(() =>
          (this.options.files?.bundle ?? bundleSiteFiles)(cwd, manifestPath),
        )
        return await this.request(
          path + '/deployments',
          'POST',
          await this.stageAssets(path, cwd, bundle, signal),
          requestId,
          signal,
        )
      }
      if (tool === 'sites_add_storage') {
        const kind = field(z.enum(['d1', 'r2']), 'kind', args.kind)
        return await this.request(
          path + '/' + kind,
          'POST',
          { name: field(name, 'name', args.name) },
          requestId,
          signal,
        )
      }
      if (tool === 'sites_set_secret') {
        const binding = field(name, 'name', args.name)
        const valueFile = field(
          SITE_ARGS.workspacePath,
          'valueFile',
          args.valueFile,
        )
        const value = await preparing(
          () => (this.options.files?.secret ?? readSiteSecret)(cwd, valueFile),
          'Could not read the secret file. Use a non-empty UTF-8 file of at most 5 KB inside this workspace.',
        )
        return await this.request(
          path + '/secrets/' + binding,
          'PUT',
          { value },
          requestId,
          signal,
        )
      }
      throw invalid('Unknown Sites tool.')
    } catch (error) {
      if (signal?.aborted) {
        return {
          error: 'sites_cancelled',
          message: 'The Sites operation was cancelled.',
        }
      }
      // People read the connection message; an agent also needs to know an
      // unanswered mutation may have landed and is only safe to repeat by key.
      if (error instanceof SitesClientError)
        return {
          error: error.code,
          // What the Sites API refused it with (`sites_usage_limit`, …), when it said.
          ...(error.serverCode ? { serverCode: error.serverCode } : {}),
          message:
            error.code === 'sites_connection_failed' &&
            IDEMPOTENT_TOOLS.has(tool)
              ? `${error.message} The operation may still be running: retry with the same requestId.`
              : error.message,
        }
      // Filesystem and validator errors must never echo file contents / secret values.
      return {
        error: 'invalid_site_request',
        message:
          error instanceof z.ZodError
            ? rejectedArguments(error)
            : 'Could not prepare the Sites request. Check arguments and workspace files.',
      }
    }
  }
}

import { afterEach, expect, test } from 'bun:test'
import { existsSync, statSync } from 'node:fs'
import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { delimiter, join, resolve } from 'node:path'
import { SitesClientError } from '../errors'
import { bundleSite } from '../local-files'
import {
  operationFailureMessage,
  operationFailureReason,
  packageInvocation,
  parseSitePreparationOutput,
  prepareSiteLocally,
  publishSite,
  type SitePreparationResult,
} from '../publish'
import {
  readSitePublishStream,
  sitePublishFailureReason,
  sitePublishAutoFixable,
  sitePublishName,
  sitePublishReasonToken,
  sitePublishResponse,
  type SitePublishEvent,
  type SitePublishFailureCode,
} from '../publish-events'

const roots: string[] = []
afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true })),
  )
})
async function project(files: Record<string, string>) {
  const root = await mkdtemp(join(tmpdir(), 'freebuff-publish-'))
  roots.push(root)
  for (const [path, content] of Object.entries(files)) {
    await mkdir(join(root, path, '..'), { recursive: true })
    await writeFile(join(root, path), content)
  }
  return root
}

const SITE = '8d0f7c62-4a5e-4b8a-9c1d-2e3f4a5b6c7d'
const prepared = (
  result: Partial<SitePreparationResult> = {},
): SitePreparationResult => ({
  kind: 'static',
  manifestPath: 'freebuff-sites-build/manifest.json',
  usesAuth: false,
  storage: { d1: [], r2: [] },
  ...result,
})
function fakeSites(
  environment: Record<string, unknown> = {},
  deploy: Record<string, unknown> = {
    operation: { id: 'op', state: 'succeeded', result: { url: 'https://new.freebuff.page' } },
  },
) {
  const calls: [string, Record<string, unknown>][] = []
  let ids = 0
  const details = {
    url: 'https://env.freebuff.page',
    bindings: [],
    auth: null,
    deployed_at: null as string | null,
    ...environment,
  }
  return {
    calls,
    id: () => `id-${++ids}`,
    tool: async (name: string, args: Record<string, unknown>) => {
      calls.push([name, args])
      if (name === 'sites_inspect')
        return {
          environment: { ...details },
          activity: { operations: [] },
        }
      if (name === 'sites_deploy') {
        details.deployed_at = '2026-10-21T00:00:00Z'
        return deploy
      }
      if (name === 'sites_set_published') {
        Object.assign(details, { published: true, unpublished_at: null })
        return { operation: { id: 'publication', state: 'succeeded' } }
      }
      if (name === 'sites_add_storage') return { operation: { id: 's', state: 'succeeded' } }
      if (name === 'sites_prepare_next')
        return { manifestPath: 'freebuff-sites-build/manifest.json' }
      return { ok: true }
    },
  }
}

test('publishing a new project creates its site, then deploys it with no agent', async () => {
  const sites = fakeSites()
  const events: SitePublishEvent[] = []
  const result = await publishSite({
    environment: 'preview',
    siteName: '  My project  ',
    tool: sites.tool,
    prepare: async () => prepared(),
    onEvent: (event) => events.push(event),
    id: sites.id,
  })
  expect(result).toEqual({
    type: 'done',
    siteId: 'id-1',
    environment: 'preview',
    url: 'https://new.freebuff.page',
  })
  expect(sites.calls.map(([name]) => name)).toEqual([
    'sites_create',
    'sites_inspect',
    'sites_deploy',
    'sites_inspect',
  ])
  expect(sites.calls[0]![1]).toEqual({ siteId: 'id-1', name: 'My project' })
  expect(sites.calls[2]![1]).toEqual({
    siteId: 'id-1',
    environment: 'preview',
    requestId: 'id-2',
    manifestPath: 'freebuff-sites-build/manifest.json',
  })
  expect(events.map((event) => (event.type === 'stage' ? event.stage : event.type))).toEqual([
    'building',
    'deploying',
    'done',
  ])
})

test('an existing site gets auth, declared storage and republishing, never a duplicate', async () => {
  const sites = fakeSites({
    unpublished_at: '2026-10-19T00:00:00Z',
    bindings: [{ name: 'DB', kind: 'd1' }],
  })
  const result = await publishSite({
    environment: 'production',
    siteId: SITE,
    tool: sites.tool,
    prepare: async () =>
      prepared({ kind: 'next', manifestPath: undefined, usesAuth: true, storage: { d1: ['DB'], r2: ['FILES'] } }),
    onEvent: () => {},
    id: sites.id,
  })
  expect(result.type).toBe('done')
  expect(sites.calls.map(([name]) => name)).toEqual([
    'sites_prepare_next',
    'sites_inspect',
    'sites_enable_auth',
    'sites_add_storage',
    'sites_deploy',
    'sites_inspect',
    'sites_set_published',
    'sites_inspect',
  ])
  expect(sites.calls[3]![1]).toMatchObject({ kind: 'r2', name: 'FILES', siteId: SITE })
  expect(sites.calls[6]![1]).toMatchObject({ published: true, environment: 'production' })
})

test('a refused tool call or a rejected deployment ends with an explanation', async () => {
  const refused = await publishSite({
    environment: 'preview',
    tool: async () => ({ error: 'sites_request_failed', message: 'Your free hosting allowance includes 20 published sites.' }),
    prepare: async () => prepared(),
    onEvent: () => {},
  })
  expect(refused).toEqual({ type: 'error', code: 'deploy_rejected', reason: 'sites_request_failed', message: 'Your free hosting allowance includes 20 published sites.' })

  const rejected = fakeSites({}, {
    operation: {
      id: 'op',
      state: 'failed',
      result: { error: 'cloudflare_rejected', provider: { codes: [10021], stage: 'worker_upload', status: 400 } },
    },
  })
  const result = await publishSite({
    environment: 'preview',
    siteId: SITE,
    tool: rejected.tool,
    prepare: async () => prepared(),
    onEvent: () => {},
  })
  expect(result.type === 'error' && result.message).toContain('failed startup validation')
  expect(result).toMatchObject({ code: 'cloudflare_startup_failed', reason: 'cf_worker_upload_10021' })

  const broken = await publishSite({
    environment: 'preview',
    tool: rejected.tool,
    prepare: async () => {
      throw new Error('/home/user/secret-path exploded')
    },
    onEvent: () => {},
    errorMessage: () => undefined,
  })
  expect(broken).toEqual({ type: 'error', code: 'unknown', message: 'Publishing failed. Try again, or ask the agent to publish.' })

  // A Next.js build that fails is a build failure, not a refused Sites request.
  const nextBuild = await publishSite({
    environment: 'preview',
    tool: async (name) =>
      name === 'sites_prepare_next'
        ? { error: 'next_prepare_failed', message: 'Next.js preparation failed while building Next.js for Workers. Inspect freebuff-sites-build/build.log for the build error.' }
        : { ok: true },
    prepare: async () => prepared({ kind: 'next', manifestPath: undefined }),
    onEvent: () => {},
  })
  expect(nextBuild).toMatchObject({ type: 'error', code: 'build_failed' })
})

test('a failure reason names the step in Publish’s own messages and nothing else', () => {
  expect(sitePublishFailureReason('Next.js preparation failed while building Next.js for Workers. Inspect freebuff-sites-build/build.log for the build error.')).toBe('next_failed_build')
  expect(sitePublishFailureReason('Next.js preparation needs Node.js 20.19 or newer in the workspace PATH.')).toBe('next_no_node')
  expect(sitePublishFailureReason("Error invoking remote method 'hosted-workspace:sites-publish': Error: Workspace closed during the request")).toBe('workspace_closed')
  expect(sitePublishFailureReason('Publishing failed while doing something new. Inspect freebuff-sites-build/build.log for the build error.')).toBe('failed_other_step')
  expect(sitePublishFailureReason('Your free hosting allowance includes 20 published sites.')).toBe('other')
})

test('a deployment still running is polled by its operation id', async () => {
  let polls = 0
  const result = await publishSite({
    environment: 'preview',
    siteId: SITE,
    tool: async (name) => {
      if (name === 'sites_deploy') return { operation: { id: 'op', state: 'running' } }
      if (name === 'sites_inspect')
        return {
          environment: { url: 'https://env.freebuff.page', bindings: [], published: true },
          activity: {
            operations: [
              { id: 'op', state: ++polls > 2 ? 'succeeded' : 'running', result: polls > 2 ? { url: 'https://done.page' } : null },
            ],
          },
        }
      return {}
    },
    prepare: async () => prepared(),
    onEvent: () => {},
    sleep: async () => {},
  })
  expect(result).toMatchObject({ type: 'done', url: 'https://done.page' })
})

test('publishing preserves a newer Unpublish made during the upload', async () => {
  const sites = fakeSites()
  let inspections = 0
  let publications = 0
  const result = await publishSite({
    environment: 'production',
    siteId: SITE,
    tool: async (name, args) => {
      if (name === 'sites_inspect')
        return {
          environment: {
            url: 'https://env.freebuff.page',
            deployed_at: '2026-10-21T00:00:00Z',
            // It was published initially, then unpublished during upload.
            published: ++inspections === 1,
          },
        }
      if (name === 'sites_set_published') {
        publications++
        return { error: 'sites_request_failed', message: 'Your free hosting allowance includes 20 published sites.' }
      }
      return sites.tool(name, args)
    },
    prepare: async () => prepared(),
    onEvent: () => {},
  })
  expect(inspections).toBe(2)
  expect(publications).toBe(0)
  expect(result).toEqual({ type: 'error', code: 'deploy_rejected', message: 'The deployment succeeded, but this environment is unpublished. Check Publication in Manage site.' })
})

test('publishing an unpublished environment reports the publication limit', async () => {
  const sites = fakeSites({ unpublished_at: '2026-10-20T00:00:00Z' })
  const result = await publishSite({
    environment: 'production',
    siteId: SITE,
    tool: async (name, args) => name === 'sites_set_published'
      ? { error: 'sites_request_failed', message: 'Your free hosting allowance includes 20 published sites.' }
      : sites.tool(name, args),
    prepare: async () => prepared(),
    onEvent: () => {},
  })
  expect(result).toEqual({ type: 'error', code: 'deploy_rejected', reason: 'sites_request_failed', message: 'Your free hosting allowance includes 20 published sites.' })
})

test('a refused or unreachable Sites request names its own code, never its message', async () => {
  const limited = await publishSite({
    environment: 'preview',
    tool: async () => ({ error: 'sites_request_failed', serverCode: 'sites_usage_limit', message: 'Your sites have reached a hosting allowance.' }),
    prepare: async () => prepared(),
    onEvent: () => {},
  })
  expect(limited).toMatchObject({ type: 'error', code: 'deploy_rejected', reason: 'sites_usage_limit' })

  const lost = await publishSite({
    environment: 'preview',
    tool: async () => ({ error: 'sites_connection_failed', message: 'Couldn’t reach Sites. Check your connection and try again.' }),
    prepare: async () => prepared(),
    onEvent: () => {},
  })
  expect(lost).toMatchObject({ type: 'error', code: 'deploy_rejected', reason: 'sites_connection_failed' })

  // A preparation failure keeps its step from the message (sitePublishFailureReason).
  const build = await publishSite({
    environment: 'preview',
    tool: async () => ({}),
    prepare: async () => {
      throw new SitesClientError(400, 'site_prepare_failed', 'The site build failed.')
    },
    onEvent: () => {},
  })
  expect(build).toEqual({ type: 'error', code: 'build_failed', message: 'The site build failed.' })
})

test('a failed deployment names Cloudflare’s stage and code, or the startup cause, as its reason', () => {
  expect(
    operationFailureReason({ id: 'a', state: 'failed', result: { provider: { stage: 'worker_upload', codes: [10021], startup: { cause: 'node_builtin' } } } }),
  ).toBe('startup_node_builtin')
  expect(
    operationFailureReason({ id: 'a', state: 'failed', result: { error: 'cloudflare_rejected', provider: { stage: 'asset upload', codes: [100324] } } }),
  ).toBe('cf_asset_upload_100324')
  expect(operationFailureReason({ id: 'a', state: 'failed', result: { provider: { status: 429 } } })).toBe('cf_status_429')
  expect(operationFailureReason({ id: 'a', state: 'failed', result: { error: 'operation_deadline' } })).toBe('op_operation_deadline')
  expect(operationFailureReason({ id: 'a', state: 'unknown' })).toBe('op_unknown')
  expect(operationFailureReason({ id: 'a', state: 'failed', result: {} })).toBeUndefined()
})

test('a successful publication receipt cannot announce done if the environment is now unpublished', async () => {
  const sites = fakeSites({ published: false, unpublished_at: '2026-10-20T00:00:00Z' })
  const events: SitePublishEvent[] = []
  const result = await publishSite({
    environment: 'preview',
    siteId: SITE,
    tool: async (name, args) => {
      if (name === 'sites_set_published')
        return { operation: { id: 'publication', state: 'succeeded' } }
      return sites.tool(name, args)
    },
    prepare: async () => prepared(),
    onEvent: (event) => events.push(event),
  })
  expect(result).toEqual({
    type: 'error',
    code: 'deploy_rejected',
    message: 'The deployment succeeded, but this environment is unpublished. Check Publication in Manage site.',
  })
  expect(events.some((event) => event.type === 'done')).toBe(false)
})

test('failure messages come from receipt codes, never vendor prose', () => {
  expect(operationFailureMessage({ id: 'a', state: 'unknown' })).toContain('did not confirm')
  expect(
    operationFailureMessage({ id: 'a', state: 'failed', result: { provider: { status: 429 } } }),
  ).toContain('rate limiting')
  expect(operationFailureMessage({ id: 'a', state: 'failed', result: {} })).toBe(
    'Cloudflare rejected the deployment.',
  )
  // Ours, not Cloudflare's: never reported as a rejection.
  for (const error of ['request_interrupted', 'operation_deadline', 'sites_data_unavailable'])
    expect(
      operationFailureMessage({ id: 'a', state: 'failed', result: { error } }),
    ).toContain('Publish again')
  expect(
    operationFailureMessage({
      id: 'a',
      state: 'failed',
      result: {
        error: 'cloudflare_rejected',
        provider: { status: 400, codes: [100324], stage: 'worker_upload' },
      },
    }),
  ).toContain('_redirects')
  expect(
    operationFailureMessage({
      id: 'a',
      state: 'failed',
      result: {
        error: 'cloudflare_rejected',
        provider: { status: 400, codes: [10068], stage: 'worker_upload' },
      },
    }),
  ).toContain('`fetch` handler')
})

test('a refused Worker startup says what to fix, from its label alone', () => {
  const startup = (label?: { cause?: string; nodeBuiltin?: string; moduleKind?: string }) =>
    operationFailureMessage({
      id: 'a',
      state: 'failed',
      result: {
        error: 'cloudflare_rejected',
        provider: { status: 400, codes: [10021], stage: 'worker_upload', startup: label },
      },
    })
  expect(startup({ cause: 'missing_module', nodeBuiltin: 'fs' })).toContain(
    'imports the Node.js module "fs"',
  )
  expect(startup({ cause: 'missing_module', nodeBuiltin: 'fs/promises' })).toContain('"fs/promises"')
  expect(startup({ cause: 'missing_module' })).toContain('not in the bundle')
  // A missing non-builtin module gets the fix for its shape.
  expect(startup({ cause: 'missing_module', moduleKind: 'file' })).toContain('not uploaded with it')
  expect(startup({ cause: 'missing_module', moduleKind: 'package' })).toContain('left out of the bundle')
  expect(startup({ cause: 'missing_module', moduleKind: 'static_manifest' })).toContain('env.ASSETS.fetch(request)')
  expect(startup({ cause: 'missing_module', moduleKind: 'cloudflare' })).toContain('`cloudflare:` module')
  // A shape this side doesn't know falls back to the general missing-module fix.
  expect(startup({ cause: 'missing_module', moduleKind: 'later' })).toContain('not in the bundle')
  for (const moduleKind of ['file', 'package', 'static_manifest', 'cloudflare'])
    expect(startup({ cause: 'missing_module', moduleKind })).toMatch(/^Cloudflare could not start the built Worker: .*publish again\.$/)
  expect(startup({ cause: 'syntax_error' })).toContain('syntax error')
  expect(startup({ cause: 'reference_error' })).toContain('request handler')
  expect(startup({ cause: 'global_scope_io' })).toContain('top level')
  expect(startup({ cause: 'startup_cpu' })).toContain('too much CPU')
  // Receipts from before the label, and labels this side doesn't know.
  const generic = 'it failed startup validation'
  expect(startup()).toContain(generic)
  expect(startup({ cause: 'unrecognized' })).toContain(generic)
  // Only a builtin-shaped name is ever quoted back.
  expect(startup({ cause: 'missing_module', nodeBuiltin: '"; rm -rf /' })).not.toContain('rm -rf')
  for (const label of ['missing_module', 'syntax_error', 'type_error', 'uncaught_other', 'startup_memory'])
    expect(startup({ cause: label })).toMatch(/^Cloudflare could not start the built Worker: .*publish again\.$/)
})

test('Windows package shims use only fixed words', () => {
  for (const action of ['install', 'build', 'wrangler'] as const) {
    const windows = packageInvocation('pnpm', action, 'win32')
    expect(windows.command).toBe('cmd.exe')
    expect(windows.args[3]).toMatch(/^[A-Za-z0-9@/_. -]+$/)
    expect(packageInvocation('bun', action, 'win32').command).toBe('bun')
  }
  expect(packageInvocation('yarn', 'build', 'linux').args).toEqual(['run', 'build'])
})

test('a static site is prepared from public files only and passes the upload checks', async () => {
  const root = await project({
    'index.html': '<h1>hi</h1>',
    'css/site.css': 'body{}',
    '.env': 'SECRET=1',
    'app.js.map': '{}',
    'freebuff-realtime/worker.js': 'private local-only helper',
  })
  const result = await prepareSiteLocally(root)
  expect(result).toMatchObject({ kind: 'static', manifestPath: 'freebuff-sites-build/manifest.json', usesAuth: false })
  const bundle = await bundleSite(root, result.manifestPath!)
  expect(bundle.entrypoint).toBe('worker.js')
  expect(bundle.assets?.map((asset) => asset.path)).toEqual(['/css/site.css', '/index.html'])
  expect(bundle.spa).toBe(false)
  expect(await readFile(join(root, '.gitignore'), 'utf8')).toContain('/freebuff-sites-build/')
})

test('a Vite app runs its build script and publishes dist as a single-page app', async () => {
  const root = await project({
    'index.html': '<div id="app"></div>',
    'node_modules/.keep': '',
    'package.json': JSON.stringify({
      name: '@me/cool-app',
      devDependencies: { vite: '^6.0.0', '@freebuff/auth': '1.0.0' },
      scripts: {
        build:
          "node -e \"const f=require('fs');f.mkdirSync('dist/.vite',{recursive:true});f.writeFileSync('dist/index.html','built');f.writeFileSync('dist/.vite/manifest.json','{}')\" # vite build",
      },
    }),
  })
  const result = await prepareSiteLocally(root)
  expect(result).toMatchObject({ kind: 'static', usesAuth: true, name: 'cool-app' })
  const bundle = await bundleSite(root, result.manifestPath!)
  expect(bundle.assets?.map((asset) => asset.path)).toEqual(['/index.html'])
  expect(bundle.spa).toBe(true)
})

test('a Wrangler Worker is bundled with its assets and declared storage', async () => {
  const root = await project({
    'package.json': JSON.stringify({ name: 'edge', devDependencies: { wrangler: '4' } }),
    'src/index.ts':
      "import { answer } from './answer'\nexport default { fetch: (_req: Request, env: { ASSETS: { fetch(r: Request): Promise<Response> } }) => Response.json({ answer }) }\n",
    'src/answer.ts': 'export const answer: number = 42\n',
    'public/index.html': '<h1>assets</h1>',
    'wrangler.jsonc': `{
      // A comment the parser must tolerate.
      "name": "edge", "main": "src/index.ts", "compatibility_date": "2026-09-01",
      "compatibility_flags": ["nodejs_compat"],
      "assets": { "directory": "./public", "binding": "ASSETS" },
      "d1_databases": [{ "binding": "DB", "database_name": "x", "database_id": "00000000-0000-0000-0000-000000000000" }],
    }`,
  })
  // The monorepo's own Wrangler stands in for the project's installed one.
  await symlink(resolve(import.meta.dir, '../../../../node_modules'), join(root, 'node_modules'))
  const result = await prepareSiteLocally(root)
  expect(result).toMatchObject({ kind: 'worker', storage: { d1: ['DB'], r2: [] } })
  const bundle = await bundleSite(root, result.manifestPath!)
  expect(bundle.entrypoint).toBe('index.js')
  expect(bundle.compatibilityFlags).toEqual(['nodejs_compat'])
  expect(bundle.assets?.map((asset) => asset.path)).toEqual(['/index.html'])
}, 60_000)

test('unsupported projects and Worker features are refused with a reason', async () => {
  await expect(
    prepareSiteLocally(await project({ 'package.json': JSON.stringify({ dependencies: { express: '4' } }) })),
  ).rejects.toThrow('could not find a supported website')
  const kv = await project({
    'package.json': JSON.stringify({ devDependencies: { wrangler: '4' } }),
    'src/index.js': 'export default { fetch: () => new Response("x") }\n',
    'wrangler.json': JSON.stringify({
      name: 'kv', main: 'src/index.js', compatibility_date: '2026-09-01',
      kv_namespaces: [{ binding: 'KV', id: 'abc' }],
    }),
  })
  await symlink(resolve(import.meta.dir, '../../../../node_modules'), join(kv, 'node_modules'))
  await expect(prepareSiteLocally(kv)).rejects.toThrow('KV namespaces')
}, 60_000)

test('automatic Worker publishing includes only the managed realtime binding and refuses custom Durable Objects', async () => {
  const binding = {
    name: 'REALTIME',
    class_name: 'FreebuffRealtime',
    script_name: 'freebuff-sites-realtime-local',
  }
  const config = {
    name: 'realtime-app',
    main: 'src/index.js',
    compatibility_date: '2026-10-01',
    durable_objects: { bindings: [binding] },
  }
  const root = await project({
    'package.json': JSON.stringify({
      name: 'realtime-app',
      devDependencies: { wrangler: '4' },
    }),
    'src/index.js': 'export default { fetch: () => new Response("ok") };\n',
    'wrangler.json': JSON.stringify(config),
  })
  await symlink(
    resolve(import.meta.dir, '../../../../node_modules'),
    join(root, 'node_modules'),
  )
  const result = await prepareSiteLocally(root)
  expect((await bundleSite(root, result.manifestPath!)).realtime).toBe(true)
  for (const invalid of [
    { ...binding, script_name: 'someone-elses-worker' },
    { ...binding, class_name: 'Custom' },
    { ...binding, name: 'CUSTOM' },
  ]) {
    await writeFile(
      join(root, 'wrangler.json'),
      JSON.stringify({ ...config, durable_objects: { bindings: [invalid] } }),
    )
    await expect(prepareSiteLocally(root)).rejects.toThrow(
      'custom Durable Objects',
    )
  }
}, 60_000)

test('Next.js is left to sites_prepare_next with its declared storage', async () => {
  const root = await project({
    'package.json': JSON.stringify({ name: 'n', dependencies: { next: '16.4.1' }, scripts: { build: 'next build' } }),
    'wrangler.toml': 'name = "n"\n[[d1_databases]]\nbinding = "DB"\n[[r2_buckets]]\nbinding = "FILES"\n',
  })
  expect(await prepareSiteLocally(root)).toMatchObject({
    kind: 'next',
    storage: { d1: ['DB'], r2: ['FILES'] },
  })
  await expect(readFile(join(root, '.gitignore'))).rejects.toThrow()

  const openNextScript = await project({
    'package.json': JSON.stringify({
      name: 'n-opennext',
      dependencies: { next: '16.4.1', '@opennextjs/cloudflare': '^1' },
      scripts: { build: 'opennextjs-cloudflare build' },
    }),
    'wrangler.jsonc': '{"name":"n-opennext","d1_databases":[{"binding":"DB"}]}',
  })
  expect(await prepareSiteLocally(openNextScript)).toMatchObject({
    kind: 'next',
    storage: { d1: ['DB'], r2: [] },
  })

  const chainedNextBuild = await project({
    'package.json': JSON.stringify({
      name: 'n-chained',
      dependencies: { next: '16.4.1' },
      scripts: { build: 'next build&&echo done' },
    }),
  })
  expect(await prepareSiteLocally(chainedNextBuild)).toMatchObject({
    kind: 'next',
    storage: { d1: [], r2: [] },
  })
})

test('preparation output is validated before it is trusted', () => {
  expect(() =>
    parseSitePreparationOutput(
      'FREEBUFF_SITE_RESULT:' + JSON.stringify({ kind: 'static', usesAuth: false, storage: { d1: ['lower'], r2: [] }, manifestPath: 'm' }),
    ),
  ).toThrow()
})

// Projects allow 100 characters; installed Desktops' Electron and both Publish
// routes refuse a site name over 80, so a longer project could not publish.
test('a project name of up to 100 characters becomes a site name every Publish route accepts', () => {
  const names = {
    ['A'.repeat(79) + ' ' + 'B'.repeat(20)]: 'A'.repeat(79),
    ['x'.repeat(79) + '\u{1F600}' + 'y'.repeat(19)]: 'x'.repeat(79),
    ['  My project  ']: 'My project',
  }
  for (const [name, expected] of Object.entries(names)) {
    expect(name.length).toBeLessThanOrEqual(100)
    expect(sitePublishName(name)).toBe(expected)
  }
  expect(sitePublishName('   ')).toBeUndefined()
  expect(sitePublishName(undefined)).toBeUndefined()
})

test('the progress stream round-trips and a stream that ends early is an error', async () => {
  const events: SitePublishEvent[] = []
  const response = sitePublishResponse(async (onEvent) => {
    onEvent({ type: 'stage', stage: 'building' })
    onEvent({ type: 'done', siteId: SITE, environment: 'preview', url: 'https://x.page' })
  }, new AbortController().signal)
  expect(await readSitePublishStream(response, (event) => events.push(event))).toEqual({
    type: 'done', siteId: SITE, environment: 'preview', url: 'https://x.page',
  })
  expect(events[0]).toEqual({ type: 'stage', stage: 'building' })
  const early = sitePublishResponse(async () => {}, new AbortController().signal)
  expect((await readSitePublishStream(early)).type).toBe('error')
  const refused = Response.json({ error: 'This chat is already publishing.' }, { status: 409 })
  expect(await readSitePublishStream(refused)).toEqual({ type: 'error', code: 'refused', message: 'This chat is already publishing.' })
})

test('a refusal to replace another chat’s deploy reaches the button with what to confirm', async () => {
  const replace = { chatId: 'chat-0', chatTitle: 'Build MARAH', url: 'https://marah.freebuff.page' }
  const response = sitePublishResponse(async (onEvent) => {
    onEvent({ type: 'error', message: 'Replace?', replace })
  }, new AbortController().signal)
  expect(await readSitePublishStream(response)).toEqual({ type: 'error', message: 'Replace?', replace })
  const malformed = sitePublishResponse(async (onEvent) => {
    onEvent({ type: 'error', message: 'Replace?', replace: { chatId: 1 } as never })
  }, new AbortController().signal)
  expect(await readSitePublishStream(malformed)).toEqual({ type: 'error', message: 'Replace?' })
})

test('a failure’s reason token survives the stream; anything else is dropped', async () => {
  const response = sitePublishResponse(async (onEvent) => {
    onEvent({ type: 'error', code: 'deploy_rejected', reason: 'sites_usage_limit', message: 'Limit.' })
  }, new AbortController().signal)
  expect(await readSitePublishStream(response)).toEqual({ type: 'error', code: 'deploy_rejected', reason: 'sites_usage_limit', message: 'Limit.' })
  const prose = sitePublishResponse(async (onEvent) => {
    onEvent({ type: 'error', code: 'deploy_rejected', reason: 'Your key sk-123 was refused', message: 'Limit.' })
  }, new AbortController().signal)
  expect(await readSitePublishStream(prose)).toEqual({ type: 'error', code: 'deploy_rejected', message: 'Limit.' })
  expect(sitePublishReasonToken('cf_asset upload', 100324)).toBe('cf_asset_upload_100324')
  expect(sitePublishReasonToken('sites', 'x'.repeat(80))).toHaveLength(64)
})

test.skipIf(process.platform === 'win32')(
  'a Bun project builds locally even when Bun is not on PATH by using bundled FREEBUFF_BUN',
  async () => {
  const root = await project({
    'index.html': '<div id="app"></div>',
    'bun.lock': '',
    'node_modules/.keep': '',
    'package.json': JSON.stringify({
      name: 'bun-app',
      devDependencies: { vite: '^6.0.0' },
      scripts: {
        build:
          "node -e \"const f=require('fs');f.mkdirSync('dist',{recursive:true});f.writeFileSync('dist/index.html','bun-built')\" # vite build",
      },
    }),
  })
  const nodeExe = process.platform === 'win32' ? 'node.exe' : 'node'
  const nodeDir = resolve(
    process.env.PATH?.split(delimiter).find((dir) => {
      try {
        return dir && statSync(join(dir, nodeExe)).isFile()
      } catch {
        return false
      }
    }) ?? '/usr/local/bin',
  )
  await withoutInstalledBun(root, nodeDir, async () => {
    const result = await prepareSiteLocally(root)
    expect(result).toMatchObject({ kind: 'static', name: 'bun-app' })
    expect(await readFile(join(root, 'freebuff-sites-build/assets/index.html'), 'utf8')).toBe('bun-built')
  })
},
)

/** PATH is only `path`, and HOME has no ~/.bun: the Bun running this test is Desktop's bundled one. */
async function withoutInstalledBun(home: string, path: string, run: () => Promise<void>) {
  const keys = ['PATH', 'HOME', 'USERPROFILE', 'BUN_INSTALL'] as const
  const previous = keys.map((key) => process.env[key])
  Object.assign(process.env, { PATH: path, HOME: home, USERPROFILE: home })
  delete process.env.BUN_INSTALL
  try {
    await run()
  } finally {
    keys.forEach((key, index) => {
      if (previous[index] === undefined) delete process.env[key]
      else process.env[key] = previous[index]
    })
  }
}

test.skipIf(process.platform === 'win32')(
  'with no Node.js, Desktop’s Bun installs and builds an npm project and leaves its package files alone',
  async () => {
    const root = await project({
      'index.html': '<div id="app"></div>',
      'vendor/vite/package.json': JSON.stringify({ name: 'vite', version: '6.0.0' }),
      'package.json': JSON.stringify({
        name: 'npm-app',
        devDependencies: { vite: 'file:./vendor/vite' },
        scripts: {
          build:
            "node -e \"const f=require('fs');f.mkdirSync('dist',{recursive:true});f.writeFileSync('dist/index.html','npm-built')\" # vite build",
        },
      }),
    })
    const packageJson = await readFile(join(root, 'package.json'), 'utf8')
    await withoutInstalledBun(root, await project({}), async () => {
      expect(await prepareSiteLocally(root)).toMatchObject({ kind: 'static', name: 'npm-app' })
    })
    expect(await readFile(join(root, 'freebuff-sites-build/assets/index.html'), 'utf8')).toBe('npm-built')
    expect(statSync(join(root, 'node_modules/vite/package.json')).isFile()).toBe(true)
    expect(await readFile(join(root, 'package.json'), 'utf8')).toBe(packageJson)
    expect(existsSync(join(root, 'bun.lock'))).toBe(false)
  },
  60_000,
)

test.skipIf(process.platform === 'win32')(
  'with no Node.js, a Wrangler Worker is bundled on Desktop’s Bun',
  async () => {
    const root = await project({
      'package.json': JSON.stringify({ name: 'edge', devDependencies: { wrangler: '4' } }),
      'src/index.ts': 'export default { fetch: () => new Response("ok") }\n',
      'wrangler.jsonc': `{
        // A comment the parser must tolerate.
        "name": "edge", "main": "src/index.ts", "compatibility_date": "2026-09-01",
        "d1_databases": [{ "binding": "DB", "database_name": "x", "database_id": "00000000-0000-0000-0000-000000000000" }],
      }`,
    })
    await symlink(resolve(import.meta.dir, '../../../../node_modules'), join(root, 'node_modules'))
    await withoutInstalledBun(root, await project({}), async () => {
      const result = await prepareSiteLocally(root)
      expect(result).toMatchObject({ kind: 'worker', storage: { d1: ['DB'], r2: [] } })
      expect((await bundleSite(root, result.manifestPath!)).entrypoint).toBe('index.js')
    })
  },
  60_000,
)

test('a failing build records its failure detail in freebuff-sites-build/build.log', async () => {
  const root = await project({
    'index.html': '<div id="app"></div>',
    'node_modules/.keep': '',
    'package.json': JSON.stringify({
      name: 'broken-app',
      devDependencies: { vite: '^6.0.0' },
      scripts: { build: 'node -e "process.exit(1)" # vite build' },
    }),
  })
  const failure = await prepareSiteLocally(root).catch((error: Error) => error)
  expect(failure).toBeInstanceOf(Error)
  expect((failure as Error).message).toContain('running the build script')
  expect(sitePublishFailureReason((failure as Error).message)).toBe('failed_build_script')
  const log = await readFile(join(root, 'freebuff-sites-build/build.log'), 'utf8')
  expect(log).toContain('Publishing failed at running the build script')
  expect(log).toContain('command failed')
})

test('only the project’s own build or startup failing is handed to the agent to fix', () => {
  const error = (code: SitePublishFailureCode, message: string, reason?: string) =>
    ({ type: 'error' as const, code, message, ...(reason ? { reason } : {}) })
  expect(sitePublishAutoFixable(error('build_failed', 'Publishing failed while running the build script. Inspect freebuff-sites-build/build.log in the project.'))).toBe(true)
  expect(sitePublishAutoFixable(error('precheck_failed', 'Freebuff could not find a supported website in this project.'))).toBe(true)
  expect(sitePublishAutoFixable(error('cloudflare_startup_failed', 'The Worker failed startup validation.', 'startup_node_builtin'))).toBe(true)
  // A missing runtime or a time limit is not the code's to fix.
  expect(sitePublishAutoFixable(error('precheck_failed', 'This project installs with Bun, but Bun was not found on PATH.'))).toBe(false)
  expect(sitePublishAutoFixable(error('precheck_failed', 'Publishing needs Node.js 20.19 or newer in the workspace PATH.'))).toBe(false)
  expect(sitePublishAutoFixable(error('build_failed', 'Publishing was cancelled or the build exceeded its 15-minute limit.'))).toBe(false)
  // Refusals, limits, Cloudflare's own trouble and another chat's deploy never are.
  expect(sitePublishAutoFixable(error('deploy_rejected', 'Your free hosting allowance includes 20 published sites.', 'sites_usage_limit'))).toBe(false)
  expect(sitePublishAutoFixable(error('cloudflare_rate_limited', 'Cloudflare is rate limiting deployments.'))).toBe(false)
  expect(sitePublishAutoFixable({ type: 'error', code: 'other_chat_deploy', message: 'Replace?', replace: { chatId: 'c', chatTitle: 't', url: 'https://x.page' } })).toBe(false)
  expect(sitePublishAutoFixable({ type: 'error', message: 'No code from an older server.' })).toBe(false)
  expect(sitePublishAutoFixable({ type: 'done', siteId: SITE, environment: 'preview', url: 'https://x.page' })).toBe(false)
})


import { afterEach, expect, test } from 'bun:test'
import { createHash } from 'node:crypto'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import {
  SITE_UPLOAD_CHUNK_FILES,
  SITE_UPLOAD_CHUNK_PATH_BYTES,
  SITE_UPLOAD_TARGET_BYTES,
  siteUploadChunks,
} from '../assets'
import { SitesClient } from '../client'
import { bundleSiteFiles } from '../local-files'

const MiB = 1024 * 1024
const siteId = 'fb44f955-0d10-4f7c-9415-b378c9a5c67c'
const roots: string[] = []
afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true })),
  )
})
const sha256 = (bytes: Buffer) =>
  createHash('sha256').update(bytes).digest('hex')

/** A site whose public files are `files` (path → bytes). */
async function site(files: Record<string, Buffer>) {
  const root = await mkdtemp(join(tmpdir(), 'site-assets-'))
  roots.push(root)
  await writeFile(join(root, 'worker.js'), 'export default {}')
  await writeFile(
    join(root, 'manifest.json'),
    JSON.stringify({
      entrypoint: 'worker.js',
      compatibilityDate: '2026-10-01',
      modules: [{ name: 'worker.js', type: 'esm', path: 'worker.js' }],
      assetsDirectory: 'public',
    }),
  )
  for (const [path, bytes] of Object.entries(files)) {
    await mkdir(join(root, 'public', path, '..'), { recursive: true })
    await writeFile(join(root, 'public', path), bytes)
  }
  return root
}

type Call = { path: string; body: any; key: string | null }
function hosting(
  answer: (call: Call) => Response | Promise<Response> = () =>
    Response.json({ operation: { id: 'receipt', state: 'succeeded' } }),
) {
  const calls: Call[] = []
  const client = new SitesClient({
    getToken: () => 'token',
    host: 'https://sites.test',
    originApp: 'desktop',
    fetcher: async (url, init) => {
      const call = {
        path: url.replace(
          `https://sites.test/api/v1/sites/${siteId}/environments/preview`,
          '',
        ),
        body: JSON.parse(String(init.body)),
        key: new Headers(init.headers).get('Idempotency-Key'),
      }
      calls.push(call)
      return answer(call)
    },
  })
  const deploy = (root: string) =>
    client.runToolWithContext(
      'sites_deploy',
      {
        siteId,
        environment: 'preview',
        requestId: 'request-1234',
        manifestPath: 'manifest.json',
      },
      root,
      'build',
    )
  return { calls, deploy }
}

test('the bundle lists static files by hash and size, and carries asset rules inline', async () => {
  const root = await site({
    'index.html': Buffer.from('<title>Home</title>'),
    _headers: Buffer.from('/*\n  X-Frame-Options: DENY\n'),
  })
  const { deployment, assetsDirectory } = await bundleSiteFiles(
    root,
    'manifest.json',
  )
  expect(assetsDirectory).toBe('public')
  expect(deployment.assets).toEqual([
    {
      path: '/_headers',
      contentBase64: Buffer.from('/*\n  X-Frame-Options: DENY\n').toString(
        'base64',
      ),
    },
    {
      path: '/index.html',
      hash: sha256(Buffer.from('<title>Home</title>')),
      size: 19,
    },
  ])
})

test('a small site is still sent whole, in one deploy request', async () => {
  const root = await site({ 'index.html': Buffer.from('<h1>hi</h1>') })
  const { calls, deploy } = hosting()
  expect(JSON.stringify(await deploy(root))).toContain('receipt')
  expect(calls.map((call) => call.path)).toEqual(['/deployments'])
  expect(calls[0].body.assets).toEqual([
    {
      path: '/index.html',
      contentBase64: Buffer.from('<h1>hi</h1>').toString('base64'),
    },
  ])
})

test('a large site uploads only the files hosting lacks, then deploys by hash with the inline files the server named', async () => {
  const big = (fill: string) => Buffer.alloc(6 * MiB, fill)
  const files = {
    'index.html': Buffer.from('<title>Home</title>'),
    'a.bin': big('a'),
    'b.bin': big('b'),
    'c.bin': big('c'),
    'kept.bin': big('k'),
  }
  const root = await site(files)
  const { calls, deploy } = hosting((call) => {
    if (call.path === '/assets')
      return Response.json({
        missing: ['/a.bin', '/b.bin', '/c.bin'],
        inline: ['/index.html'],
      })
    if (call.path === '/assets/upload')
      return Response.json({ uploaded: call.body.files.length })
    return Response.json({ operation: { id: 'receipt', state: 'succeeded' } })
  })
  expect(JSON.stringify(await deploy(root))).toContain('receipt')
  expect(calls.map((call) => call.path)).toEqual([
    '/assets',
    // 6 MiB each: a 16 MiB request holds two.
    '/assets/upload',
    '/assets/upload',
    '/deployments',
  ])
  // The check names every file by hash and sends no bytes.
  expect(calls[0].body.assets).toHaveLength(5)
  expect(JSON.stringify(calls[0].body)).not.toContain('contentBase64')
  const uploaded = calls
    .filter((call) => call.path === '/assets/upload')
    .flatMap((call) => call.body.files)
  expect(uploaded.map((file: { path: string }) => file.path)).toEqual([
    '/a.bin',
    '/b.bin',
    '/c.bin',
  ])
  expect(Buffer.from(uploaded[2].contentBase64, 'base64')).toEqual(
    files['c.bin'],
  )
  // Neither the check nor an upload is an operation.
  expect(calls.slice(0, 3).every((call) => call.key === null)).toBe(true)
  const deployment = calls.at(-1)!
  expect(deployment.key).toBe('request-1234')
  const assets = Object.fromEntries(
    deployment.body.assets.map((asset: { path: string }) => [
      asset.path,
      asset,
    ]),
  )
  expect(assets['/index.html']).toEqual({
    path: '/index.html',
    hash: sha256(files['index.html']),
    size: files['index.html'].length,
    contentBase64: files['index.html'].toString('base64'),
  })
  expect(assets['/kept.bin']).toEqual({
    path: '/kept.bin',
    hash: sha256(files['kept.bin']),
    size: 6 * MiB,
  })
})

test('a file that changes after it was hashed is not uploaded', async () => {
  const root = await site({
    'a.bin': Buffer.alloc(9 * MiB, 'a'),
  })
  const { calls, deploy } = hosting(async (call) => {
    if (call.path === '/assets') {
      // The build rewrites the file between the bundle and its upload.
      await writeFile(join(root, 'public', 'a.bin'), Buffer.alloc(9 * MiB, 'z'))
      return Response.json({ missing: ['/a.bin'], inline: [] })
    }
    throw new Error('nothing may be uploaded or deployed')
  })
  expect(await deploy(root)).toEqual({
    error: 'invalid_site_request',
    message: 'Site file changed during upload. Rebuild and retry.',
  })
  expect(calls.map((call) => call.path)).toEqual(['/assets'])
})

test('a backend without uploads gets the site whole; a briefly rate-limited upload waits and retries', async () => {
  const root = await site({ 'a.bin': Buffer.alloc(9 * MiB, 'a') })
  const old = hosting((call) =>
    call.path === '/assets'
      ? Response.json(
          { error: 'route_not_found', message: 'Sites route not found.' },
          { status: 404 },
        )
      : Response.json({ operation: { id: 'receipt', state: 'succeeded' } }),
  )
  expect(JSON.stringify(await old.deploy(root))).toContain('receipt')
  expect(old.calls.map((call) => call.path)).toEqual([
    '/assets',
    '/deployments',
  ])
  expect(old.calls[1].body.assets[0].contentBase64).toBeDefined()

  let refused = false
  const limited = hosting((call) => {
    if (call.path === '/assets')
      return Response.json({ missing: ['/a.bin'], inline: [] })
    if (call.path === '/assets/upload' && !refused) {
      refused = true
      return Response.json(
        { error: 'sites_upload_rate_limited', message: 'Too many.' },
        { status: 429, headers: { 'Retry-After': '1' } },
      )
    }
    if (call.path === '/assets/upload') return Response.json({ uploaded: 1 })
    return Response.json({ operation: { id: 'receipt', state: 'succeeded' } })
  })
  expect(JSON.stringify(await limited.deploy(root))).toContain('receipt')
  expect(limited.calls.map((call) => call.path)).toEqual([
    '/assets',
    '/assets/upload',
    '/assets/upload',
    '/deployments',
  ])
})

test('upload requests stay within their file, byte and path budgets', () => {
  const files = (count: number, size: number, path = (i: number) => `/f${i}`) =>
    Array.from({ length: count }, (_, i) => ({ path: path(i), size }))
  // A file larger than the target still goes, alone.
  expect(
    siteUploadChunks([
      { path: '/a', size: 1 },
      { path: '/big', size: 25 * MiB },
      { path: '/b', size: 1 },
    ]).map((chunk) => chunk.map((file) => file.path)),
  ).toEqual([['/a'], ['/big'], ['/b']])
  for (const chunk of siteUploadChunks(files(2_500, 1)))
    expect(chunk.length).toBeLessThanOrEqual(SITE_UPLOAD_CHUNK_FILES)
  for (const chunk of siteUploadChunks(files(40, MiB)))
    expect(chunk.reduce((sum, file) => sum + file.size, 0)).toBeLessThanOrEqual(
      SITE_UPLOAD_TARGET_BYTES,
    )
  const long = siteUploadChunks(
    files(400, 1, (i) => `/${'長'.repeat(100)}${i}`),
  )
  expect(long.length).toBeGreaterThan(1)
  for (const chunk of long)
    expect(
      chunk.reduce((sum, file) => sum + Buffer.byteLength(file.path), 0),
    ).toBeLessThanOrEqual(SITE_UPLOAD_CHUNK_PATH_BYTES)
  expect(siteUploadChunks([])).toEqual([])
})

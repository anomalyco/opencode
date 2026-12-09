import * as fs from 'fs'
import os from 'os'
import path from 'path'

import { afterEach, beforeEach, describe, expect, test } from 'bun:test'

import { initialSessionState } from '../run-state'

import type { Logger } from '@codebuff/common/types/contracts/logger'

// The cache is a persisted file whose stale or wrong entry would silently
// change what every later chat in the project sees, so each build here is
// compared byte for byte with a build that has no cache.

const HOUR_AGO = new Date(Date.now() - 60 * 60 * 1000)

describe('symbol index cache', () => {
  let projectRoot: string
  let cacheDir: string
  let builds: { cacheHits?: number; cacheMisses?: number }[]

  const logger: Logger = {
    debug: (data: unknown, message?: string) => {
      if (message === 'Built the symbol index') builds.push(data as never)
    },
    info: () => {},
    warn: () => {},
    error: () => {},
  }

  /** Writes a file with an mtime old enough for its parse to be stored. */
  const writeSource = (relativePath: string, text: string) => {
    const file = path.join(projectRoot, relativePath)
    fs.mkdirSync(path.dirname(file), { recursive: true })
    fs.writeFileSync(file, text)
    fs.utimesSync(file, HOUR_AGO, HOUR_AGO)
  }

  /** The symbol index exactly as a chat's prompt would serialize it. */
  const buildIndex = async (options: { cache: boolean }) => {
    const state = await initialSessionState({
      cwd: projectRoot,
      agentDefinitions: [],
      knowledgeFiles: {},
      skillsLoader: async () => ({}),
      symbolIndexCacheDir: cacheDir,
      // A copy of the real fs counts as injected, so it never caches.
      fs: options.cache ? fs.promises : { ...fs.promises },
      logger,
    })
    const { fileTokenScores, tokenCallers } = state.fileContext
    return JSON.stringify({ fileTokenScores, tokenCallers })
  }

  const expectMatchesColdBuild = async () => {
    const cached = await buildIndex({ cache: true })
    const cold = await buildIndex({ cache: false })
    expect(cached).toBe(cold)
    return builds.at(-2)!
  }

  beforeEach(() => {
    const base = fs.mkdtempSync(path.join(os.tmpdir(), 'symbol-index-cache-'))
    projectRoot = path.join(base, 'project')
    cacheDir = path.join(base, 'cache')
    builds = []
    writeSource(
      'src/math.ts',
      'export function add(a: number, b: number) { return a + b }\n',
    )
    writeSource(
      'src/report.ts',
      "import { add } from './math'\nexport function total() { return add(1, 2) }\n",
    )
    writeSource('tools/plot.py', 'def plot(points):\n    return draw(points)\n')
  })

  afterEach(() => {
    fs.rmSync(path.dirname(projectRoot), { recursive: true, force: true })
  })

  test('a warm build reuses every parse and matches a cold build', async () => {
    expect(await expectMatchesColdBuild()).toMatchObject({
      cacheHits: 0,
      cacheMisses: 3,
    })
    expect(await expectMatchesColdBuild()).toMatchObject({
      cacheHits: 3,
      cacheMisses: 0,
    })
  })

  test('after edits, a delete and an add, only those files are parsed again', async () => {
    await buildIndex({ cache: true })

    writeSource(
      'src/math.ts',
      'export function add(a: number, b: number) { return a + b }\nexport function sub(a: number, b: number) { return a - b }\n',
    )
    fs.rmSync(path.join(projectRoot, 'tools/plot.py'))
    writeSource(
      'src/chart.ts',
      'export function chart() { return sub(3, 1) }\n',
    )

    expect(await expectMatchesColdBuild()).toMatchObject({
      cacheHits: 1,
      cacheMisses: 2,
    })
    expect(await expectMatchesColdBuild()).toMatchObject({
      cacheHits: 3,
      cacheMisses: 0,
    })
  })

  test('a same-size edit with its old mtime restored is still parsed again', async () => {
    await buildIndex({ cache: true })

    // `touch -r`, `cp -p` and rsync put an old mtime back; ctime still moves.
    writeSource(
      'src/math.ts',
      'export function mul(a: number, b: number) { return a * b }\n',
    )

    expect(await expectMatchesColdBuild()).toMatchObject({ cacheMisses: 1 })
  })

  test('a corrupt cache file is ignored, then rewritten', async () => {
    await buildIndex({ cache: true })
    const [cacheFile] = fs.readdirSync(cacheDir)
    fs.writeFileSync(path.join(cacheDir, cacheFile!), '{"version": 1, "fil')

    expect(await expectMatchesColdBuild()).toMatchObject({
      cacheHits: 0,
      cacheMisses: 3,
    })
    expect(await expectMatchesColdBuild()).toMatchObject({ cacheHits: 3 })
  })

  test('an injected fs never writes the cache to this disk', async () => {
    await buildIndex({ cache: false })

    expect(fs.existsSync(cacheDir)).toBe(false)
  })

  test('a write keeps the 20 newest caches and never deletes a file it did not write', async () => {
    fs.mkdirSync(cacheDir)
    const createdAt = (minutesAgo: number) =>
      new Date(HOUR_AGO.getTime() - minutesAgo * 60 * 1000)
    const place = (name: string, minutesAgo: number) => {
      const file = path.join(cacheDir, name)
      fs.writeFileSync(file, '{}')
      fs.utimesSync(file, createdAt(minutesAgo), createdAt(minutesAgo))
    }
    const otherCaches = Array.from(
      { length: 21 },
      (_, index) => `${index.toString(16).padStart(32, '0')}.json`,
    )
    otherCaches.forEach((name, index) => place(name, index))
    place(`${'f'.repeat(32)}.json.${crypto.randomUUID()}.tmp`, 120)
    place('notes.json', 300)
    place('upload.tmp', 300)

    await buildIndex({ cache: true })

    const left = fs.readdirSync(cacheDir).sort()
    expect(
      left.filter((name) => /^[0-9a-f]{32}\.json$/.test(name)),
    ).toHaveLength(20)
    // The two oldest other caches went; the stale temp file of a write that
    // never finished went with them.
    expect(left).not.toContain(otherCaches[19])
    expect(left).not.toContain(otherCaches[20])
    expect(left.filter((name) => name.endsWith('.tmp'))).toEqual(['upload.tmp'])
    expect(left).toContain('notes.json')
  })
})

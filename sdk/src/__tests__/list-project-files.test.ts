import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  promises,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'fs'
import os from 'os'
import path from 'path'

import {
  flattenTree,
  getProjectFileTree,
} from '@codebuff/common/project-file-tree'
import { afterEach, describe, expect, it } from 'bun:test'

import { getBundledRgPath } from '../native/ripgrep'
import { listProjectFilesWithRipgrep } from '../tools/list-project-files'

const roots: string[] = []
const realRg = getBundledRgPath()
const rgPathBefore = process.env.CODEBUFF_RG_PATH
afterEach(() => {
  for (const root of roots.splice(0)) {
    rmSync(root, { recursive: true, force: true })
  }
  if (rgPathBefore === undefined) delete process.env.CODEBUFF_RG_PATH
  else process.env.CODEBUFF_RG_PATH = rgPathBefore
})

/** Runs `script` (POSIX sh) as ripgrep; returns the directory holding it. */
function fakeRipgrep(script: string): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'codebuff-fake-rg-'))
  roots.push(dir)
  writeFileSync(path.join(dir, 'rg'), `#!/bin/sh\n${script}\n`, { mode: 0o755 })
  process.env.CODEBUFF_RG_PATH = path.join(dir, 'rg')
  return dir
}

async function waitForPid(pidFile: string): Promise<number> {
  for (let i = 0; i < 200; i++) {
    const pid = existsSync(pidFile) && Number(readFileSync(pidFile, 'utf8'))
    if (pid) return pid
    await Bun.sleep(10)
  }
  throw new Error('ripgrep never started')
}

async function exits(pid: number): Promise<boolean> {
  for (let i = 0; i < 200; i++) {
    try {
      process.kill(pid, 0)
    } catch {
      return true
    }
    await Bun.sleep(10)
  }
  return false
}

function project(files: Record<string, string>): string {
  const root = mkdtempSync(path.join(os.tmpdir(), 'codebuff-list-files-'))
  roots.push(root)
  for (const [file, contents] of Object.entries(files)) {
    mkdirSync(path.dirname(path.join(root, file)), { recursive: true })
    writeFileSync(path.join(root, file), contents)
  }
  return root
}

async function walkEverything(root: string): Promise<string[]> {
  const tree = await getProjectFileTree({
    projectRoot: root,
    fs: promises,
    maxFiles: Infinity,
  })
  return flattenTree(tree)
    .map((node) => node.filePath)
    .sort()
}

async function listWithRipgrep(root: string): Promise<string[]> {
  const listing = await listProjectFilesWithRipgrep({ projectRoot: root })
  // Undefined would mean the caller silently walked instead.
  expect(listing).toBeDefined()
  expect(listing!.scanLimit).toBeUndefined()
  return [...listing!.files].sort()
}

describe('listProjectFilesWithRipgrep', () => {
  it('lists exactly the files the uncapped walk lists', async () => {
    const root = project({
      '.gitignore': 'dist/\n*.log\n.env*\n!.env.example\n.codebuffignore\n',
      '.env.example': '',
      '.env.local': '',
      'dist/bundle.js': '',
      'debug.log': '',
      'Crash.LOG': '',
      // Itself gitignored, and still applied.
      '.codebuffignore': 'generated/\n',
      'generated/types.ts': '',
      'packages/app/.codebuffignore': 'fixtures/\n*.snap\n',
      'packages/app/.gitignore': 'out/\n',
      'packages/app/src/index.ts': '',
      'packages/app/src/index.snap': '',
      'packages/app/fixtures/big.json': '',
      'packages/app/out/main.js': '',
      'docs/.manicodeignore': 'drafts/\n',
      'docs/guide.md': '',
      'docs/drafts/wip.md': '',
      'node_modules/pkg/index.js': '',
      '.git/HEAD': '',
      '.venv/lib/site.py': '',
      'app.min.js': '',
      'package-lock.json': '',
      'pkg.egg-info/PKG-INFO': '',
      '.DS_Store': '',
      '.github/workflows/ci.yml': '',
      '.config/tool.json': '',
      // ripgrep stops applying the outer .gitignore inside a nested
      // repository; the walker does not.
      'vendor/lib/.git/HEAD': '',
      'vendor/lib/trace.log': '',
      'vendor/lib/lib.ts': '',
    })
    symlinkSync('packages/app/src', path.join(root, 'linked-src'))
    symlinkSync('docs/guide.md', path.join(root, 'guide-link.md'))
    symlinkSync('nowhere', path.join(root, 'broken-link'))

    const walked = await walkEverything(root)
    // Each rule above decides at least one file.
    expect(walked).toEqual(
      expect.arrayContaining([
        '.env.example',
        '.github/workflows/ci.yml',
        'docs/.manicodeignore',
        'guide-link.md',
        'linked-src/index.ts',
        'packages/app/src/index.ts',
        'vendor/lib/lib.ts',
      ]),
    )
    for (const hidden of [
      '.codebuffignore',
      '.env.local',
      'Crash.LOG',
      'app.min.js',
      'dist/bundle.js',
      'docs/drafts/wip.md',
      'generated/types.ts',
      'node_modules/pkg/index.js',
      'packages/app/fixtures/big.json',
      'packages/app/out/main.js',
      'packages/app/src/index.snap',
      'vendor/lib/trace.log',
    ]) {
      expect(walked).not.toContain(hidden)
    }

    expect(await listWithRipgrep(root)).toEqual(walked)
  })

  for (const agentDir of ['', 'packages/web/']) {
    it(`re-includes what .gitignore excluded when ${agentDir || 'the root'}'s .codebuffignore says so`, async () => {
      const root = project({
        '.gitignore': 'dist/\n*.log\n',
        [`${agentDir}.codebuffignore`]: '!dist/\n!keep.log\n',
        'packages/web/dist/app.js': '',
        'packages/web/keep.log': '',
        'packages/web/other.log': '',
        'packages/web/index.ts': '',
      })

      const walked = await walkEverything(root)
      expect(walked).toContain('packages/web/keep.log')
      expect(walked).not.toContain('packages/web/other.log')

      expect(await listWithRipgrep(root)).toEqual(walked)
    })
  }

  // The walker tests a directory's bare name against its parent's rules
  // before it descends, then its `dir/` form for each file inside. A `!` that
  // matches only the `dir/` form still leaves the directory pruned.
  for (const [name, files, walkerLists] of [
    [
      'keeps a directory pruned when only `!*/` re-includes it',
      { '.gitignore': '*\n!*/\n!*.ts\n', 'a.ts': '', 'src/x.ts': '' },
      ['a.ts'],
    ],
    [
      'keeps a default directory pruned when only `!.next/` re-includes it',
      {
        '.gitignore': '!.next/\n!.next/**\n',
        'index.ts': '',
        '.next/a.js': '',
      },
      ['.gitignore', 'index.ts'],
    ],
  ] as const) {
    it(name, async () => {
      const root = project(files)
      const walked = await walkEverything(root)
      expect(walked).toEqual([...walkerLists])
      expect(await listWithRipgrep(root)).toEqual(walked)
    })
  }

  it.skipIf(process.platform === 'win32')(
    'hands ripgrep its ignore file in a new directory only this user can open',
    async () => {
      // On a shared /tmp another account can create or swap any name directly
      // in it, between this process checking the file and ripgrep reading it.
      const scratch = fakeRipgrep(
        [
          'for arg; do',
          '  if [ "$prev" = --ignore-file ]; then',
          '    ls -ldn "$(dirname "$arg")" > "$(dirname "$0")/seen"',
          '    echo "$arg" >> "$(dirname "$0")/seen"',
          '  fi',
          '  prev=$arg',
          'done',
          `exec '${realRg}' "$@"`,
        ].join('\n'),
      )
      const root = project({ 'src/a.ts': '' })

      expect(await listWithRipgrep(root)).toEqual(['src/a.ts'])

      const [dirListing, ignoreFile] = readFileSync(
        path.join(scratch, 'seen'),
        'utf8',
      )
        .trim()
        .split('\n')
      const ignoreDir = path.dirname(ignoreFile!)
      expect(ignoreDir).not.toBe(path.resolve(os.tmpdir()))
      const [mode, , owner] = dirListing!.split(/\s+/)
      expect(mode).toMatch(/^drwx------/)
      expect(Number(owner)).toBe(process.getuid!())
      // Removed once the listing is done.
      expect(existsSync(ignoreDir)).toBe(false)
    },
  )

  it.skipIf(process.platform === 'win32')(
    'kills its ripgrep when cancelled',
    async () => {
      const scratch = fakeRipgrep(
        'echo $$ > "$(dirname "$0")/pid"\nexec sleep 30',
      )
      const abort = new AbortController()
      const listing = listProjectFilesWithRipgrep({
        projectRoot: project({ 'a.ts': '' }),
        signal: abort.signal,
      }).then(
        () => 'listed',
        () => 'cancelled',
      )
      const pid = await waitForPid(path.join(scratch, 'pid'))

      abort.abort()

      expect(await listing).toBe('cancelled')
      expect(await exits(pid)).toBe(true)
    },
    5000,
  )

  it.skipIf(process.platform === 'win32')(
    'still lists for one caller when another sharing its ripgrep is cancelled',
    async () => {
      const scratch = fakeRipgrep(
        `echo $$ > "$(dirname "$0")/pid"\nsleep 1\nexec '${realRg}' "$@"`,
      )
      const root = project({ 'a.ts': '' })
      const abort = new AbortController()
      const cancelled = listProjectFilesWithRipgrep({
        projectRoot: root,
        signal: abort.signal,
      }).then(
        () => 'listed',
        () => 'cancelled',
      )
      const kept = listProjectFilesWithRipgrep({
        projectRoot: root,
        signal: new AbortController().signal,
      })
      await waitForPid(path.join(scratch, 'pid'))

      abort.abort()

      expect(await cancelled).toBe('cancelled')
      expect((await kept)?.files).toEqual(['a.ts'])
    },
    5000,
  )
})

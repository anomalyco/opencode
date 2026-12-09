import { spawn } from 'child_process'
import { promises as fsPromises } from 'fs'
import os from 'os'
import path from 'path'

import { DEFAULT_IGNORED_PATHS } from '@codebuff/common/constants/paths'
import {
  createProjectIgnoreFilter,
  DEFAULT_MAX_FILES,
  flattenTree,
  getProjectFileTree,
  isShallowScanRoot,
} from '@codebuff/common/project-file-tree'
import { PROJECT_IGNORE_FILES } from '@codebuff/common/util/project-ignore'

import { getBundledRgPath } from '../native/ripgrep'

import type { CodebuffFileSystem } from '@codebuff/common/types/filesystem'
import type { ChildProcessByStdio } from 'child_process'
import type { Readable } from 'stream'

export type ProjectFileListing = {
  /** POSIX paths relative to the project root. */
  files: string[]
  /** The limit the scan hit, such as "10000-file limit"; unset when complete. */
  scanLimit?: string
}

const RIPGREP_TIMEOUT_SECONDS = 20
const RIPGREP_MAX_FILES = 500_000
/** The ignore files ripgrep cannot read. */
const AGENT_IGNORE_FILES: readonly string[] = PROJECT_IGNORE_FILES.filter(
  (name) => name !== '.gitignore',
)

/** Keeps or drops each path on its own, such as a glob or a directory prefix. */
type SelectFiles = (files: readonly string[]) => string[]

const selectAll: SelectFiles = (files) => [...files]

/**
 * Every file `getProjectFileTree` would list, narrowed by `select`. On the
 * real local disk (`useRipgrep`) the bundled ripgrep lists them with no file
 * cap; an injected filesystem, a shallow-scanned root or a ripgrep that cannot
 * run gets the capped walk.
 */
export async function listProjectFiles(params: {
  projectRoot: string
  fs: CodebuffFileSystem
  useRipgrep?: boolean
  select?: SelectFiles
  signal?: AbortSignal
}): Promise<ProjectFileListing> {
  const { projectRoot, fs, select = selectAll, signal } = params
  const listed = params.useRipgrep
    ? await listProjectFilesWithRipgrep({ projectRoot, select, signal })
    : undefined
  if (listed) return listed

  const files = flattenTree(await getProjectFileTree({ projectRoot, fs })).map(
    (node) => node.filePath,
  )
  return files.length >= DEFAULT_MAX_FILES
    ? { files: select(files), scanLimit: `${DEFAULT_MAX_FILES}-file limit` }
    : { files: select(files) }
}

/**
 * ripgrep only prunes. Every path it lists then goes through the walker's own
 * ignore chain (`createProjectIgnoreFilter`), which has the final word, so the
 * result is exact as long as ripgrep never drops a file the walker keeps:
 * - It prunes by the defaults only as directories, so a default file rule
 *   (`.env.*`) is left to the chain, and below every `.gitignore`, so a
 *   `!.env.example` there still re-includes, as in the walker.
 * - It cannot read `.codebuffignore` or `.manicodeignore`. When one of those
 *   re-includes with `!`, possibly something `.gitignore` excluded, the
 *   listing is redone without `.gitignore` pruning. Such a file is found only
 *   where something else is listed beside or below it.
 * The chain is per path, so it runs after `select`: a narrow glob pays for
 * its matches, not for the whole project. Undefined when ripgrep cannot run;
 * the caller then walks. A cancelled `signal` rejects with its reason instead,
 * so a cancelled call never falls back to the walk.
 */
export async function listProjectFilesWithRipgrep(params: {
  projectRoot: string
  select?: SelectFiles
  signal?: AbortSignal
}): Promise<ProjectFileListing | undefined> {
  const { select = selectAll, signal } = params
  const projectRoot = path.resolve(params.projectRoot)
  if (isShallowScanRoot(projectRoot)) return undefined

  signal?.throwIfAborted()
  const candidates = await waitForCandidates(projectRoot, signal)
  if (!candidates) return undefined

  const selected = select(candidates.files)
  const isIgnored = await createProjectIgnoreFilter({
    projectRoot,
    fs: fsPromises,
    ignoreFileDirs: (
      candidates.ignoreFiles ?? (await findIgnoreFiles(projectRoot, selected))
    ).map(parentDir),
  })
  // Depth-first with each directory's entries in name order, like the tree:
  // with `/` as `\0`, `a/b` sorts before `a.ts`. A path never holds a NUL.
  const files = selected
    .filter((file) => !isIgnored(file))
    .map((file) => file.replaceAll('/', '\0'))
    .sort()
    .map((key) => key.replaceAll('\0', '/'))
  return candidates.scanLimit
    ? { files, scanLimit: candidates.scanLimit }
    : { files }
}

/** ripgrep's listing before the ignore chain, and its ignore files if known. */
type Candidates = {
  files: readonly string[]
  scanLimit?: string
  ignoreFiles?: string[]
}

/**
 * One ripgrep listing of a root at a time, shared by every caller: the
 * harness runs up to 8 read tools at once, and concurrent ripgrep walks of one
 * tree each take about as long as all of them in a row. A cancelled caller
 * stops waiting at once; ripgrep is killed when no caller is left waiting.
 */
type SharedListing = {
  candidates: Promise<Candidates | undefined>
  stop: AbortController
  waiting: number
}

const listingsInFlight = new Map<string, SharedListing>()

function waitForCandidates(
  projectRoot: string,
  signal: AbortSignal | undefined,
): Promise<Candidates | undefined> {
  let listing = listingsInFlight.get(projectRoot)
  if (!listing) {
    const stop = new AbortController()
    const started: SharedListing = {
      stop,
      waiting: 0,
      candidates: listCandidates(projectRoot, stop.signal).finally(() => {
        if (listingsInFlight.get(projectRoot) === started) {
          listingsInFlight.delete(projectRoot)
        }
      }),
    }
    listingsInFlight.set(projectRoot, (listing = started))
  }
  const shared = listing
  // A caller with no signal can never leave, so it keeps ripgrep running.
  shared.waiting++
  if (!signal) return shared.candidates
  return new Promise((resolve, reject) => {
    const onAbort = () => {
      if (--shared.waiting === 0) {
        if (listingsInFlight.get(projectRoot) === shared) {
          listingsInFlight.delete(projectRoot)
        }
        shared.stop.abort()
      }
      reject(signal.reason)
    }
    signal.addEventListener('abort', onAbort, { once: true })
    shared.candidates
      .finally(() => signal.removeEventListener('abort', onAbort))
      .then(resolve, reject)
  })
}

async function listCandidates(
  projectRoot: string,
  signal: AbortSignal,
): Promise<Candidates | undefined> {
  let rgPath: string
  try {
    rgPath = getBundledRgPath(import.meta.url)
  } catch {
    return undefined
  }
  return withDefaultDirectoriesIgnoreFile(async (defaultsFile) => {
    // The walker follows symlinks (it stats, never lstats), reads
    // `.gitignore` outside a git repository, and reads nothing above the root
    // or outside the project's own ignore files.
    const args = [
      '--files',
      '--null',
      '--path-separator',
      '/',
      '--hidden',
      '--follow',
      '--no-config',
      '--no-require-git',
      '--no-ignore-dot',
      '--no-ignore-exclude',
      '--no-ignore-global',
      '--no-ignore-parent',
      // `ignore` matches case-insensitively by default.
      '--ignore-file-case-insensitive',
      // Lowest precedence, below every .gitignore, as the walker's defaults
      // are.
      ...(defaultsFile ? ['--ignore-file', defaultsFile] : []),
    ]
    const unpruned = [...args, '--no-ignore-vcs']
    const run = (rgArgs: string[]) =>
      runRipgrepFiles(rgPath, rgArgs, projectRoot, signal)

    // The root's own agent ignore files, the usual place for a `!`, are read
    // first, so that case costs no second pass.
    const reincludesAtRoot = await agentIgnoreFilesReinclude(projectRoot, [
      ...AGENT_IGNORE_FILES,
    ])
    if (reincludesAtRoot) return run(unpruned)
    const listing = await run(args)
    if (!listing) return undefined
    // Whether a nested agent ignore file re-includes needs every ignore file,
    // not just those above the paths a caller selects.
    const ignoreFiles = await findIgnoreFiles(projectRoot, listing.files)
    return (await agentIgnoreFilesReinclude(projectRoot, ignoreFiles))
      ? run(unpruned)
      : { ...listing, ignoreFiles }
  })
}

/**
 * The ignore files in every directory above a listed file, ignored or not:
 * the walker reads them in each directory it enters. A directory with nothing
 * listed under it has no file for its rules to drop.
 */
async function findIgnoreFiles(
  projectRoot: string,
  files: readonly string[],
): Promise<string[]> {
  const dirs = new Set([''])
  for (const file of files) {
    for (
      let dir = parentDir(file);
      dir && !dirs.has(dir);
      dir = parentDir(dir)
    ) {
      dirs.add(dir)
    }
  }
  const candidates = [...dirs].flatMap((dir) =>
    PROJECT_IGNORE_FILES.map((name) => (dir ? `${dir}/${name}` : name)),
  )
  // In batches: a 500,000-file listing can hold 100,000 directories.
  const found: string[] = []
  for (let i = 0; i < candidates.length; i += 1000) {
    const batch = candidates.slice(i, i + 1000)
    const exists = await Promise.all(
      batch.map((file) =>
        fsPromises.access(path.join(projectRoot, file)).then(
          () => true,
          () => false,
        ),
      ),
    )
    found.push(...batch.filter((_, j) => exists[j]))
  }
  return found
}

function parentDir(posixPath: string): string {
  return posixPath.slice(0, Math.max(posixPath.lastIndexOf('/'), 0))
}

async function agentIgnoreFilesReinclude(
  projectRoot: string,
  ignoreFiles: string[],
): Promise<boolean> {
  const agentIgnoreFiles = ignoreFiles.filter((file) =>
    AGENT_IGNORE_FILES.includes(path.posix.basename(file)),
  )
  const contents = await Promise.all(
    agentIgnoreFiles.map((file) =>
      fsPromises.readFile(path.join(projectRoot, file), 'utf8').catch(() => ''),
    ),
  )
  return contents.some((text) =>
    text.split('\n').some((line) => line.trim().startsWith('!')),
  )
}

/**
 * ripgrep takes extra ignore rules only from a file. It goes in a new
 * directory only this user can open (`mkdtemp` makes it 0700), not at a fixed
 * name in a shared temp directory, where another account could create or swap
 * it and so prune what the walker keeps, which the filter cannot undo. It is
 * removed once `use` settles. A file that cannot be written costs only speed:
 * ripgrep then descends into `node_modules`, and the filter drops it.
 */
async function withDefaultDirectoriesIgnoreFile<T>(
  use: (file: string | undefined) => Promise<T>,
): Promise<T> {
  const contents = DEFAULT_IGNORED_PATHS.map((pattern) =>
    pattern.endsWith('/') ? `${pattern}\n` : `${pattern}/\n`,
  ).join('')
  const dir = await fsPromises
    .mkdtemp(path.join(os.tmpdir(), 'codebuff-rg-'))
    .catch(() => undefined)
  try {
    const file = dir && path.join(dir, 'default-ignore')
    const written =
      file &&
      (await fsPromises.writeFile(file, contents, { flag: 'wx' }).then(
        () => true,
        () => false,
      ))
    return await use(written ? file : undefined)
  } finally {
    if (dir)
      await fsPromises.rm(dir, { recursive: true, force: true }).catch(() => {})
  }
}

/**
 * `rg --files` output as paths. Exit 2 means some paths could not be read (a
 * broken symlink, an unreadable folder) and the rest were listed, which is
 * what the walker does with them too.
 */
function runRipgrepFiles(
  rgPath: string,
  args: string[],
  cwd: string,
  signal: AbortSignal,
): Promise<ProjectFileListing | undefined> {
  return new Promise((resolve) => {
    if (signal.aborted) {
      resolve(undefined)
      return
    }
    let child: ChildProcessByStdio<null, Readable, null>
    try {
      child = spawn(rgPath, args, { cwd, stdio: ['ignore', 'pipe', 'ignore'] })
    } catch {
      resolve(undefined)
      return
    }

    const chunks: Buffer[] = []
    let count = 0
    let scanLimit: string | undefined
    const stop = (limit: string) => {
      scanLimit ??= limit
      child.kill('SIGKILL')
    }
    const timer = setTimeout(
      () => stop(`${RIPGREP_TIMEOUT_SECONDS}-second time limit`),
      RIPGREP_TIMEOUT_SECONDS * 1000,
    )
    const onAbort = () => child.kill('SIGKILL')
    signal.addEventListener('abort', onAbort, { once: true })
    const settle = (listing: ProjectFileListing | undefined) => {
      clearTimeout(timer)
      signal.removeEventListener('abort', onAbort)
      resolve(signal.aborted ? undefined : listing)
    }

    child.stdout.on('data', (chunk: Buffer) => {
      if (scanLimit) return
      chunks.push(chunk)
      for (let i = chunk.indexOf(0); i !== -1; i = chunk.indexOf(0, i + 1)) {
        count++
      }
      if (count >= RIPGREP_MAX_FILES) stop(`${RIPGREP_MAX_FILES}-file limit`)
    })
    child.once('error', () => settle(undefined))
    child.once('close', (code) => {
      // Text after the last NUL is a record cut off by a kill, or nothing.
      const files = Buffer.concat(chunks)
        .toString('utf8')
        .split('\0')
        .slice(0, -1)
      if (scanLimit) {
        settle({ files: files.slice(0, RIPGREP_MAX_FILES), scanLimit })
      } else if (code === 0 || code === 1 || (code === 2 && files.length > 0)) {
        settle({ files })
      } else {
        settle(undefined)
      }
    })
  })
}

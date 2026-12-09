import { spawn, spawnSync } from 'child_process'
import {
  existsSync,
  readdirSync,
  readFileSync,
  readlinkSync,
  rmSync,
  writeFileSync,
} from 'fs'
import os from 'os'
import path from 'path'

import { AnalyticsEvent } from '@codebuff/common/constants/analytics-events'
import type {
  TerminalCommandBroker,
  TerminalCommandProcess,
  TerminalCommandSpawnRequest,
} from '@codebuff/sdk'
import type { ChildProcess } from 'child_process'

import { getCliEnv, getSystemProcessEnv } from './env'
import { trackHelperProcess } from './helper-process-telemetry'
import { reportWindowsTerminalFailure } from './windows-terminal-health'

export const TERMINAL_COMMAND_BROKER_FLAG = '--terminal-command-broker'
/** Beside it: a signal from outside the owning CLI stops the command in its own time. */
const STOPS_ON_SIGNAL_FLAG = '--stops-on-signal'
const TERMINAL_COMMAND_BROKER_ENV = 'CODEBUFF_TERMINAL_COMMAND_BROKER'
const TERMINAL_COMMAND_BROKER_PROTOCOL_ENV =
  'CODEBUFF_TERMINAL_COMMAND_BROKER_PROTOCOL'

const MAX_REQUEST_BYTES = 4 * 1024 * 1024
const MAX_PROTOCOL_BYTES = 64 * 1024
// A signal that ends the broker from outside (`kill <pid>`) first asks the
// command to stop. Anything still running after this is killed.
const STOP_GRACE_MS = 10_000
// A kill of the whole group reached the command as well. Given this long to
// end by it, the command is not sent a second TERM.
const STOP_SETTLE_MS = 150
// A broker killed outright: how long its pipes may stay open before its
// orphaned group is killed, then before the pipes are let go regardless.
const ORPHAN_GROUP_GRACE_MS = 250
const ORPHAN_PIPE_RELEASE_MS = 750
const STOP_SIGNAL_NUMBERS = { SIGHUP: 1, SIGINT: 2, SIGTERM: 15 } as const
type StopSignal = keyof typeof STOP_SIGNAL_NUMBERS
const PROTOCOL_FILE_PREFIX = 'freebuff-terminal-command-broker-'
const TERMINAL_COMMAND_BROKER_RECOVERY = 'Restart Freebuff and try again.'
const INCOMPLETE_RESPONSE_MESSAGE =
  'terminal command broker returned an invalid response: the result file was empty or cut off'

export type TerminalBrokerFailureStage = 'spawn' | 'stdio' | 'completion'
export type TerminalBrokerFailureCode =
  | 'failed_to_connect'
  | 'enoent'
  | 'eacces'
  | 'eperm'
  | 'epipe'
  | 'invalid_response'
  | 'protocol_missing'
  | 'response_too_large'
  | 'unknown'

export type TerminalBrokerFailureTelemetry = {
  stage: TerminalBrokerFailureStage
  failureCode: TerminalBrokerFailureCode
}

type BrokerProtocol =
  | { ok: true; exitCode: number | null }
  | { ok: false; error: string }

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

export function classifyTerminalBrokerFailure(
  error: unknown,
): TerminalBrokerFailureCode {
  const rawCode =
    error && typeof error === 'object' && 'code' in error
      ? String((error as NodeJS.ErrnoException).code ?? '').toUpperCase()
      : ''
  if (rawCode === 'ENOENT') return 'enoent'
  if (rawCode === 'EACCES') return 'eacces'
  if (rawCode === 'EPERM') return 'eperm'
  if (rawCode === 'EPIPE') return 'epipe'

  const message = errorMessage(error).toLowerCase()
  if (message.includes('failed to connect')) return 'failed_to_connect'
  if (message.includes('invalid response')) return 'invalid_response'
  if (message.includes('protocol response was missing')) {
    return 'protocol_missing'
  }
  if (message.includes('response was too large')) return 'response_too_large'
  return 'unknown'
}

function reportTerminalBrokerFailure({
  stage,
  failureCode,
}: TerminalBrokerFailureTelemetry): void {
  reportWindowsTerminalFailure(AnalyticsEvent.TERMINAL_BROKER_SPAWN_FAILED, {
    stage,
    failureCode,
  })
}

/**
 * Why the temp directory cannot hold the broker's one-shot result file, or
 * null when it can. Only consulted after a broker failure: a full or read-only
 * temp directory is the one cause a restart cannot fix (and makes worse — the
 * restarted CLI unpacks its renderer into the same directory), so it gets its
 * own guidance instead of "restart".
 */
export function probeTempDirectory(
  directory: string = os.tmpdir(),
): string | null {
  const probePath = path.join(
    directory,
    `${PROTOCOL_FILE_PREFIX}probe-${process.pid}-${crypto.randomUUID()}`,
  )
  try {
    writeFileSync(probePath, 'x'.repeat(4096), { flag: 'wx', mode: 0o600 })
    return null
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code
    if (code === 'ENOSPC' || code === 'EDQUOT') {
      return `The temp directory ${directory} is full.`
    }
    if (code === 'EROFS' || code === 'EACCES' || code === 'EPERM') {
      return `The temp directory ${directory} is not writable.`
    }
    return `The temp directory ${directory} could not be written (${code ?? errorMessage(error)}).`
  } finally {
    removeProtocolFile(probePath)
  }
}

function tempDirectoryRecovery(problem: string): string {
  return `${problem} Free up space there (or set TMPDIR to a writable directory), then run the command again. Freebuff does not need to be restarted.`
}

function brokerFailure(
  error: unknown,
  tempDirectoryProblem: string | null = null,
): Error {
  const message = errorMessage(error)
  if (tempDirectoryProblem) {
    return new Error(
      `${message}\n\n${tempDirectoryRecovery(tempDirectoryProblem)}`,
    )
  }
  return new Error(
    message.includes(TERMINAL_COMMAND_BROKER_RECOVERY)
      ? message
      : `${message}\n\n${TERMINAL_COMMAND_BROKER_RECOVERY}`,
  )
}

export function isTerminalCommandBrokerInvocation(
  argv: string[],
  env: NodeJS.ProcessEnv = getSystemProcessEnv(),
): boolean {
  const brokerFlagIndex = argv.indexOf(TERMINAL_COMMAND_BROKER_FLAG)
  const endOfOptionsIndex = argv.indexOf('--')
  return (
    env[TERMINAL_COMMAND_BROKER_ENV] === '1' &&
    brokerFlagIndex !== -1 &&
    (endOfOptionsIndex === -1 || brokerFlagIndex < endOfOptionsIndex)
  )
}

function isSpawnRequest(value: unknown): value is TerminalCommandSpawnRequest {
  if (!value || typeof value !== 'object') return false
  const request = value as Partial<TerminalCommandSpawnRequest>
  return (
    typeof request.executable === 'string' &&
    request.executable.length > 0 &&
    Array.isArray(request.args) &&
    request.args.every((arg) => typeof arg === 'string') &&
    typeof request.cwd === 'string' &&
    request.cwd.length > 0 &&
    Boolean(request.env) &&
    typeof request.env === 'object' &&
    !Array.isArray(request.env) &&
    Object.values(request.env).every((value) => typeof value === 'string')
  )
}

export function protocolPathFromEnv(
  env: NodeJS.ProcessEnv = getSystemProcessEnv(),
): string {
  const protocolPath = env[TERMINAL_COMMAND_BROKER_PROTOCOL_ENV]
  if (!protocolPath) {
    throw new Error('terminal command broker protocol path was invalid')
  }

  const resolvedProtocolPath = path.resolve(protocolPath)
  if (
    path.dirname(resolvedProtocolPath) !== path.resolve(os.tmpdir()) ||
    !path.basename(resolvedProtocolPath).startsWith(PROTOCOL_FILE_PREFIX)
  ) {
    throw new Error('terminal command broker protocol path was invalid')
  }
  return resolvedProtocolPath
}

function createProtocolPath(): string {
  return path.join(
    os.tmpdir(),
    `${PROTOCOL_FILE_PREFIX}${process.pid}-${crypto.randomUUID()}.json`,
  )
}

function removeProtocolFile(protocolPath: string): void {
  try {
    rmSync(protocolPath, { force: true })
  } catch {
    // Windows antivirus and indexers can briefly hold a closed temp file open.
    // Protocol cleanup must never replace the command's real result with EPERM.
  }
}

/**
 * Write the one-shot result file. `wx` creates the file BEFORE writing, so on
 * a full disk (ENOSPC/EDQUOT) the write throws after leaving an EMPTY file —
 * which the parent used to read and hand to JSON.parse, surfacing as the
 * opaque "JSON Parse error: Unexpected EOF". Remove the partial file so the
 * parent sees a missing response, and say why on the command's stderr.
 */
export function writeProtocolResponse(
  protocolPath: string,
  message: BrokerProtocol,
  {
    writeFile = writeFileSync,
    removeFile = removeProtocolFile,
    writeDiagnostic = (line: string) => process.stderr.write(line),
  }: {
    writeFile?: typeof writeFileSync
    removeFile?: (protocolPath: string) => void
    writeDiagnostic?: (line: string) => void
  } = {},
): void {
  const payload = `${JSON.stringify(message)}\n`
  if (Buffer.byteLength(payload) > MAX_PROTOCOL_BYTES) {
    throw new Error('terminal command broker response was too large')
  }
  try {
    // A constrained one-shot file avoids Bun's unreliable custom stdio pipes on
    // Windows. `wx` ensures even an accidentally reused path is never replaced.
    writeFile(protocolPath, payload, {
      encoding: 'utf8',
      flag: 'wx',
      mode: 0o600,
    })
  } catch (error) {
    removeFile(protocolPath)
    try {
      writeDiagnostic(
        `\nFreebuff could not record this command's result in ${path.dirname(protocolPath)}: ${errorMessage(error)}\n`,
      )
    } catch {
      // The diagnostic is best-effort; the parent still reports the failure.
    }
    throw error
  }
}

function writeProtocol(message: BrokerProtocol): void {
  writeProtocolResponse(protocolPathFromEnv(), message)
}

function waitForParentDisconnect(): Promise<void> {
  const parentPid = process.ppid
  return new Promise<void>((resolve) => {
    let settled = false
    const finish = () => {
      if (settled) return
      settled = true
      clearInterval(parentPoll)
      resolve()
    }
    const parentIsAlive = () => {
      if (process.ppid !== parentPid) return false
      try {
        process.kill(parentPid, 0)
        return true
      } catch (error) {
        return (error as NodeJS.ErrnoException).code === 'EPERM'
      }
    }
    // Polling avoids another custom stdio pipe. Bun's Windows implementation
    // has produced unhandled `Failed to connect` rejections while opening those
    // extra channels, which terminated the whole interactive CLI.
    const parentPoll = setInterval(() => {
      if (!parentIsAlive()) finish()
    }, 100)
  })
}

/** Exists while the owning CLI itself is signalling the group (an abort or a
 *  timeout). It escalates on its own clock, so the broker must not add to it. */
const ownerStopPath = (protocolPath: string) => `${protocolPath}.stop`

/**
 * Resolves when something other than the owning CLI tells this broker to end.
 * Left to its default, the signal ended the broker alone: the command ran on as
 * an orphan in its group, and its result was lost with the broker.
 *
 * A signal from the owner still ends the broker at once, as it always has. It
 * reached the command too, since the owner signals the whole group.
 */
function waitForOutsideStop(protocolPath: string): Promise<StopSignal> {
  // Windows delivers no such signal, and its tree is not a process group.
  if (process.platform === 'win32') return new Promise(() => {})
  return new Promise((resolve) => {
    for (const signal of Object.keys(STOP_SIGNAL_NUMBERS) as StopSignal[]) {
      process.on(signal, () => {
        const ownerStop = ownerStopPath(protocolPath)
        if (existsSync(ownerStop)) {
          removeProtocolFile(ownerStop)
          // KILL rather than the signal again: no runtime can have kept a
          // handler for it.
          process.kill(process.pid, 'SIGKILL')
          return
        }
        // Later ones are ignored, the group's own TERM included.
        resolve(signal)
      })
    }
  })
}

type ProcessEntry = {
  pid: number
  parent: number
  group: number
  /** With the pid, names one process: a reused pid starts at another time. */
  start: string
}

/** One `/proc/<pid>/stat` line; null for a zombie or anything unreadable. */
export function parseProcStat(line: string): ProcessEntry | null {
  // The name is in parentheses and may hold spaces and parentheses itself.
  const fields = line.slice(line.lastIndexOf(')') + 2).split(' ')
  const [state, parent, group] = fields
  const start = fields[19]
  if (!start || state === 'Z' || state === 'X') return null
  return {
    pid: Number.parseInt(line, 10),
    parent: Number(parent),
    group: Number(group),
    start,
  }
}

/** Every live process, or null when they cannot be listed. */
function listProcesses(): ProcessEntry[] | null {
  if (process.platform === 'linux') {
    try {
      // Another PID namespace's /proc (`unshare --pid`) names other processes.
      if (readlinkSync('/proc/self') !== String(process.pid)) return null
      return readdirSync('/proc')
        .filter((name) => /^\d+$/.test(name))
        .flatMap((name) => {
          try {
            return parseProcStat(readFileSync(`/proc/${name}/stat`, 'utf8')) ?? []
          } catch {
            return []
          }
        })
    } catch {
      return null
    }
  }
  const result = spawnSync(
    'ps',
    ['-A', '-o', 'pid=,ppid=,pgid=,stat=,lstart='],
    {
      encoding: 'utf8',
      env: { ...getSystemProcessEnv(), LC_ALL: 'C' },
      maxBuffer: 8 * 1024 * 1024,
      timeout: 500,
    },
  )
  if (result.error || result.status !== 0) return null
  return result.stdout.split('\n').flatMap((line) => {
    const [pid, parent, group, state, ...start] = line.trim().split(/\s+/)
    if (!pid || state?.startsWith('Z') || Number(pid) === result.pid) return []
    return {
      pid: Number(pid),
      parent: Number(parent),
      group: Number(group),
      start: start.join(' '),
    }
  })
}

function signalProcess(pid: number, signal: NodeJS.Signals): void {
  try {
    process.kill(pid, signal)
  } catch {
    // It ended first.
  }
}

/**
 * Ask everything this broker started to stop and wait for it, at most
 * `STOP_GRACE_MS`. Resolves the command's own result, or null when it has none.
 *
 * A program in a process group of its own (`timeout`, `setsid`) is reached by
 * descent instead. One that detached itself from its parents is not ours any
 * more. A pid is only signalled while it is still the process that was seen.
 */
async function stopOwnProcesses(
  commandResult: Promise<BrokerProtocol>,
  parentDisconnected: Promise<void>,
  commandProcess: () => ChildProcess | undefined,
): Promise<BrokerProtocol | null> {
  const deadline = Date.now() + STOP_GRACE_MS
  const sleep = (ms: number) =>
    new Promise<void>((resolve) => setTimeout(resolve, ms))
  const state: { message: BrokerProtocol | null; parentGone: boolean } = {
    message: null,
    parentGone: false,
  }
  const commandEnded = commandResult.then((result) => {
    state.message = result
  })
  const parentLeft = parentDisconnected.then(() => {
    state.parentGone = true
  })

  /** Descendants outside the group: pid to start time. */
  const known = new Map<number, string>()
  const look = () => {
    const all = listProcesses()
    if (!all) return null
    const ours = new Set([process.pid])
    for (const entry of all)
      if (known.get(entry.pid) === entry.start) ours.add(entry.pid)
    for (let before = 0; before !== ours.size; ) {
      before = ours.size
      for (const entry of all) if (ours.has(entry.parent)) ours.add(entry.pid)
    }
    for (const entry of all)
      if (ours.has(entry.pid) && entry.group !== process.pid)
        known.set(entry.pid, entry.start)
    return {
      inGroup: all.some(
        ({ pid, group }) => group === process.pid && pid !== process.pid,
      ),
      outside: all.filter(({ pid, start }) => known.get(pid) === start),
    }
  }
  const signalOutside = (
    signal: NodeJS.Signals,
    seen: ReturnType<typeof look>,
  ) => {
    if (seen) for (const { pid } of seen.outside) signalProcess(pid, signal)
    else commandProcess()?.kill(signal)
  }

  // Seen before the shell ends: after that its children have other parents.
  look()
  await Promise.race([commandEnded, parentLeft, sleep(STOP_SETTLE_MS)])
  if (!state.parentGone) {
    // Snapshot before TERM can reparent outside children. Signal the group
    // first so those children cannot unblock its shell before it gets TERM.
    const seen = look()
    if (!state.message) signalProcess(-process.pid, 'SIGTERM')
    signalOutside('SIGTERM', seen)
  }
  for (let polls = 0; !state.parentGone && Date.now() < deadline; polls++) {
    const seen = look()
    if (state.message && seen && !seen.inGroup && seen.outside.length === 0) {
      break
    }
    await Promise.race([parentLeft, sleep(polls < 20 ? 50 : 250)])
  }
  signalOutside('SIGKILL', look())
  return state.message
}

async function reapOwnProcessGroup(): Promise<never> {
  if (process.platform === 'win32') {
    const killer = spawn(
      'taskkill.exe',
      ['/pid', String(process.pid), '/t', '/f'],
      { detached: true, stdio: 'ignore', windowsHide: true },
    )
    killer.unref()
    await new Promise((resolve) => setTimeout(resolve, 1_000))
    process.exit(1)
  }
  try {
    process.kill(-process.pid, 'SIGKILL')
  } catch {
    process.exit(1)
  }
  process.exit(1)
}

async function readRequest(): Promise<TerminalCommandSpawnRequest> {
  const chunks: Buffer[] = []
  let totalBytes = 0
  for await (const chunk of process.stdin) {
    const buffer = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)
    totalBytes += buffer.length
    if (totalBytes > MAX_REQUEST_BYTES) {
      throw new Error('terminal command broker request exceeded 4 MiB')
    }
    chunks.push(buffer)
  }

  const raw = Buffer.concat(chunks).toString('utf8')
  if (raw.trim() === '') {
    throw new Error('terminal command broker received an empty request')
  }
  let value: unknown
  try {
    value = JSON.parse(raw)
  } catch {
    throw new Error('terminal command broker received an incomplete request')
  }
  if (!isSpawnRequest(value)) {
    throw new Error('terminal command broker received an invalid request')
  }
  return value
}

/** Run inside the detached helper process. It never initializes OpenTUI. */
export async function serveTerminalCommandBroker(): Promise<void> {
  const stop: { signal?: StopSignal } = {}
  let commandProcess: ChildProcess | undefined
  const stopsOnSignal = process.argv.includes(STOPS_ON_SIGNAL_FLAG)
  const outsideStop = !stopsOnSignal
    ? new Promise<void>(() => {})
    : waitForOutsideStop(
        getSystemProcessEnv()[TERMINAL_COMMAND_BROKER_PROTOCOL_ENV] ?? '',
      ).then((signal) => {
        stop.signal = signal
      })
  const parentDisconnected = waitForParentDisconnect()
  const commandResult = (async (): Promise<BrokerProtocol> => {
    try {
      const request = await readRequest()
      if (stop.signal) return { ok: true, exitCode: null }
      const child = spawn(request.executable, request.args, {
        cwd: request.cwd,
        env: request.env,
        // Commands are non-interactive. Their output is relayed through the
        // broker, while stdin is EOF and no console handle exists to inherit.
        stdio: ['ignore', 'inherit', 'inherit'],
        detached: false,
        windowsHide: true,
      })
      commandProcess = child
      const exitCode = await new Promise<number | null>((resolve, reject) => {
        child.once('error', reject)
        child.once('close', resolve)
      })
      return { ok: true, exitCode }
    } catch (error) {
      return { ok: false, error: errorMessage(error) }
    }
  })()

  const outcome = await Promise.race([
    commandResult.then((message) => ({ kind: 'result', message }) as const),
    parentDisconnected.then(() => ({ kind: 'parent-disconnected' }) as const),
    outsideStop.then(() => ({ kind: 'stopped' }) as const),
  ])
  if (outcome.kind === 'parent-disconnected') return reapOwnProcessGroup()
  // A signal to the whole group can end the shell before it is handled here: a
  // shell ended by a signal waits for it, so its children get their time too.
  if (
    stopsOnSignal &&
    process.platform !== 'win32' &&
    outcome.kind === 'result' &&
    outcome.message.ok &&
    outcome.message.exitCode === null &&
    !stop.signal
  ) {
    await Promise.race([
      outsideStop,
      parentDisconnected,
      new Promise((resolve) => setTimeout(resolve, STOP_SETTLE_MS)),
    ])
  }
  let message: BrokerProtocol
  const stopSignal = stop.signal
  if (stopSignal) {
    const result = await stopOwnProcesses(
      commandResult,
      parentDisconnected,
      () => commandProcess,
    )
    message =
      result && (!result.ok || result.exitCode !== null)
        ? result
        : // No code of its own: a shell's code for the signal, never a success.
          { ok: true, exitCode: 128 + STOP_SIGNAL_NUMBERS[stopSignal] }
  } else if (outcome.kind === 'result') {
    message = outcome.message
  } else {
    return reapOwnProcessGroup()
  }

  try {
    writeProtocol(message)
  } catch {
    // Without a protocol response, the parent reports an actionable broker
    // failure. Keep the shell tree contained even when the temp write fails.
    await reapOwnProcessGroup()
  }

  // Normal cleanup belongs to this detached process. In particular, Windows
  // taskkill must not block the parent CLI's renderer thread after every
  // successful command.
  await reapOwnProcessGroup()
}

export function parseProtocol(value: string): BrokerProtocol {
  // An empty or truncated file is a write that failed part-way (a full temp
  // directory), not a protocol violation: never surface JSON.parse's own
  // "Unexpected EOF", which names nothing a user can act on.
  if (value.trim() === '') throw new Error(INCOMPLETE_RESPONSE_MESSAGE)
  let parsed: unknown
  try {
    parsed = JSON.parse(value)
  } catch {
    throw new Error(INCOMPLETE_RESPONSE_MESSAGE)
  }
  if (!parsed || typeof parsed !== 'object' || !('ok' in parsed)) {
    throw new Error('terminal command broker returned an invalid response')
  }
  if (
    parsed.ok === true &&
    'exitCode' in parsed &&
    (typeof parsed.exitCode === 'number' || parsed.exitCode === null)
  ) {
    return { ok: true, exitCode: parsed.exitCode }
  }
  if (
    parsed.ok === false &&
    'error' in parsed &&
    typeof parsed.error === 'string'
  ) {
    return { ok: false, error: parsed.error }
  }
  throw new Error('terminal command broker returned an invalid response')
}

function terminateProcessGroup(
  child: ChildProcess,
  signal: NodeJS.Signals,
): void {
  if (!child.pid) return
  if (process.platform === 'win32') {
    spawnSync('taskkill.exe', ['/pid', String(child.pid), '/t', '/f'], {
      stdio: 'ignore',
      windowsHide: true,
      timeout: 5_000,
    })
    return
  }
  try {
    process.kill(-child.pid, signal)
  } catch {
    try {
      child.kill(signal)
    } catch {}
  }
}

function isProcessGroupAlive(child: ChildProcess): boolean {
  if (!child.pid) return false
  if (process.platform === 'win32') {
    return child.exitCode === null && child.signalCode === null
  }
  try {
    process.kill(-child.pid, 0)
    return true
  } catch {
    return false
  }
}

function defaultBrokerInvocation(): {
  executable: string
  args: string[]
} {
  return {
    executable: process.execPath,
    args:
      getCliEnv().CODEBUFF_IS_BINARY === 'true'
        ? [TERMINAL_COMMAND_BROKER_FLAG]
        : [
            path.join(import.meta.dir, '..', 'entry.ts'),
            TERMINAL_COMMAND_BROKER_FLAG,
          ],
  }
}

let terminalStopsOnSignal = () => false
/** Injected: the helper process loads this file, and no session store. */
export function setTerminalStopsOnSignal(on: () => boolean): void {
  terminalStopsOnSignal = on
}

export function createTerminalCommandBroker({
  invocation = defaultBrokerInvocation,
  terminate = terminateProcessGroup,
  reportFailure = reportTerminalBrokerFailure,
  probeTempDir = probeTempDirectory,
  stopsOnSignal = () => terminalStopsOnSignal(),
}: {
  invocation?: () => { executable: string; args: string[] }
  terminate?: typeof terminateProcessGroup
  reportFailure?: (failure: TerminalBrokerFailureTelemetry) => void
  probeTempDir?: () => string | null
  /** Asked as each command starts. Off, a signal to the broker ends it alone, as it always has. */
  stopsOnSignal?: () => boolean
} = {}): TerminalCommandBroker {
  const tempDirectoryProblem = (): string | null => {
    try {
      return probeTempDir()
    } catch {
      return null
    }
  }

  const report = (stage: TerminalBrokerFailureStage, error: unknown): void => {
    try {
      reportFailure({
        stage,
        failureCode: classifyTerminalBrokerFailure(error),
      })
    } catch {
      // An injected or future reporter must never replace the broker failure.
    }
  }

  return {
    // `reapOwnProcessGroup` runs when the shell exits. Windows has no group: a
    // process whose parent shell is gone is outside taskkill's tree.
    ...(process.platform === 'win32' ? {} : { endsWithShell: true }),
    start(request): TerminalCommandProcess {
      let child: ChildProcess
      let terminationRequested = false
      const protocolPath = createProtocolPath()
      const stops = stopsOnSignal()
      try {
        const { executable, args } = invocation()
        child = spawn(executable, stops ? [...args, STOPS_ON_SIGNAL_FLAG] : args, {
          env: {
            ...getSystemProcessEnv(),
            [TERMINAL_COMMAND_BROKER_ENV]: '1',
            [TERMINAL_COMMAND_BROKER_PROTOCOL_ENV]: protocolPath,
          },
          // Do not add custom fd 3/4 pipes here. On Windows, Bun establishes
          // each pipe through node:net and can reject that handshake outside
          // ChildProcess's error event, crashing the CLI as an unhandled
          // rejection. Standard stdin/stdout/stderr are sufficient: the spawn
          // request uses stdin and the result uses the one-shot protocol file.
          stdio: ['pipe', 'pipe', 'pipe'],
          detached: true,
          windowsHide: true,
        })
      } catch (error) {
        report('spawn', error)
        removeProtocolFile(protocolPath)
        throw brokerFailure(error)
      }
      // Bun can return a child with null pipes for ENOENT, then emit the spawn
      // error asynchronously. Always observe it, including the synchronous
      // validation-failure path below, so a missing helper cannot crash the CLI.
      child.once('error', () => {})
      trackHelperProcess('terminal_command', child)
      if (!child.stdin || !child.stdout || !child.stderr) {
        terminate(child, 'SIGKILL')
        removeProtocolFile(protocolPath)
        const error = new Error('could not open terminal command broker pipes')
        report('stdio', error)
        throw brokerFailure(error)
      }

      // Cancellation can close the broker while this small request is still
      // flushing. The process completion path reports real startup failures;
      // keep a late EPIPE from becoming an unrelated uncaught exception.
      child.stdin.on('error', () => {})
      child.stdin.end(JSON.stringify(request))

      let hasClosed = false
      const closed = new Promise<NodeJS.Signals | null>((resolve, reject) => {
        child.once('error', reject)
        child.once('close', (_code, signal) => {
          hasClosed = true
          resolve(signal)
        })
      })
      // A broker that stops on signals answers TERM, INT and HUP itself, so one
      // that dies by a signal was killed outright (`kill -9`) and never reaped
      // its group. The command still holds the broker's stdout and stderr, so
      // `close` would wait for it forever: end the orphaned group, then, if
      // something outside the group still holds the pipes, let them go.
      if (stops && process.platform !== 'win32') {
        child.once('exit', (_code, signal) => {
          if (!signal || terminationRequested) return
          setTimeout(() => {
            if (hasClosed) return
            terminate(child, 'SIGKILL')
            setTimeout(() => {
              if (hasClosed) return
              child.stdout?.destroy()
              child.stderr?.destroy()
            }, ORPHAN_PIPE_RELEASE_MS).unref()
          }, ORPHAN_GROUP_GRACE_MS).unref()
        })
      }
      // Ended by a signal it could not answer, and not one of ours: the
      // terminal is fine, so nothing here asks for a restart.
      let outsideSignal: NodeJS.Signals | null = null
      const completion = closed
        .then((signal) => {
          let payload: Buffer
          try {
            payload = readFileSync(protocolPath)
          } catch (error) {
            if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
              if (stops && process.platform !== 'win32' && !terminationRequested)
                outsideSignal = signal
              throw new Error(
                'terminal command broker protocol response was missing',
              )
            }
            throw error
          }
          if (payload.byteLength > MAX_PROTOCOL_BYTES) {
            throw new Error('terminal command broker response was too large')
          }
          return parseProtocol(payload.toString('utf8').trim())
        })
        .catch((error) => {
          if (terminationRequested) throw brokerFailure(error)
          if (outsideSignal) {
            throw new Error(
              `the terminal command was stopped by ${outsideSignal}; its exit code is unknown`,
            )
          }
          report('completion', error)
          // Each command gets a fresh broker, so a temp-directory problem is
          // recoverable in place once space is freed; only probe when the
          // result itself was lost, never on a spawn error.
          const resultLost =
            error instanceof Error &&
            (error.message === INCOMPLETE_RESPONSE_MESSAGE ||
              error.message.includes('protocol response was missing'))
          throw brokerFailure(error, resultLost ? tempDirectoryProblem() : null)
        })
        .then((message) => {
          if (!message.ok) throw new Error(message.error)
          return message.exitCode
        })
        .finally(() => {
          removeProtocolFile(protocolPath)
          removeProtocolFile(ownerStopPath(protocolPath))
        })

      return {
        pid: child.pid,
        stdout: child.stdout,
        stderr: child.stderr,
        completion,
        kill: (signal) => {
          terminationRequested = true
          // SIGKILL needs no telling: the broker never sees it.
          if (stops && signal !== 'SIGKILL' && process.platform !== 'win32') {
            try {
              writeFileSync(ownerStopPath(protocolPath), '', { mode: 0o600 })
            } catch {
              // Full or read-only temp directory: the broker then stops the
              // group itself, inside the caller's own escalation.
            }
          }
          terminate(child, signal)
        },
        isAlive: () => isProcessGroupAlive(child),
      }
    },
  }
}

export const terminalCommandBroker = createTerminalCommandBroker()

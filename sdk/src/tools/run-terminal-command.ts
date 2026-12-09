import { spawn, spawnSync } from 'child_process'
import { closeSync, mkdtempSync, openSync, statSync, writeFileSync } from 'fs'
import { Readable as NodeReadable } from 'stream'
import * as os from 'os'
import * as path from 'path'

import type {
  ChildProcess,
  ChildProcessWithoutNullStreams,
} from 'child_process'
import type { Readable } from 'stream'

import { COMMAND_TIMEOUT_HINT } from '../../../common/src/tools/params/tool/run-terminal-command'
import { TERMINAL_COMMAND_TIMING_EVENT } from '../../../common/src/util/axiom-only-log'
import { shellMismatchHint } from '../../../common/src/util/shell-mismatch-hint'
import { stripColors } from '../../../common/src/util/string'
import { getSystemProcessEnv } from '../env'
import { createWindowsBashNotFoundError, findWindowsBash } from './windows-bash'

import type { CodebuffToolOutput } from '../../../common/src/tools/list'
import type { Logger } from '../../../common/src/types/contracts/logger'

const COMMAND_OUTPUT_LIMIT = 50_000
const TRUNCATION_MARKER = '\n[...TRUNCATED DUE TO LENGTH...]\n'
const MAX_PENDING_COLOR_SEQUENCE_LENGTH = 32
const INCOMPLETE_COLOR_SEQUENCE_REGEX = /\x1B\[[0-9;]*$/
// Grace period between SIGTERM and SIGKILL for commands that trap or ignore
// SIGTERM.
const KILL_ESCALATION_MS = 1500
const PROCESS_EXIT_POLL_MS = 25
// How an exited BACKGROUND shell's surviving group is watched, only for a host
// that asked for exits (`onBackgroundCommandExit`).
const BACKGROUND_GROUP_POLL_MS = 1000
// A group often outlives its shell by a moment. Looked at once, early, so that
// moment does not cost a whole poll.
const BACKGROUND_GROUP_FIRST_POLL_MS = 100
const BACKGROUND_GROUP_WATCH_MAX_MS = 24 * 60 * 60 * 1000

/** A BACKGROUND command that ended on its own, with nothing of it running. */
export type BackgroundCommandExit = {
  processId: number
  command: string
  /** When it was started (Unix milliseconds). */
  startedAt: number
  /** The shell's exit code. Null when a signal ended it or it was lost. */
  exitCode: number | null
  stdoutPath: string
  stderrPath: string
}

export type TerminalCommandSpawnRequest = {
  executable: string
  args: string[]
  cwd: string
  env: NodeJS.ProcessEnv
  /**
   * The command text, exactly as the tool received it. Present ONLY for a
   * broker that {@link TerminalCommandBroker.ownsShell}: that broker runs this
   * through its own shell, and `executable`/`args` are then empty. Absent for
   * every other broker, whose request is unchanged.
   */
  command?: string
}

/** A command process whose complete descendant tree has one owner. */
export interface TerminalCommandProcess {
  pid?: number
  stdout: Readable
  stderr: Readable
  /** Settles after stdout/stderr drain; brokers also finish tree cleanup. */
  completion: Promise<number | null>
  kill(signal: NodeJS.Signals): void
  isAlive(): boolean
  write?(data: string): void
  resize?(cols: number, rows: number): void
}

/**
 * Host-provided process boundary for interactive applications.
 *
 * A broker must start the requested executable without attaching it to the
 * host's console and return a handle that owns the complete process tree.
 * Headless SDK consumers can omit this and use the direct process runner.
 */
export interface TerminalCommandBroker {
  start(request: TerminalCommandSpawnRequest): TerminalCommandProcess
  /**
   * Set by a broker that runs {@link TerminalCommandSpawnRequest.command}
   * through a shell of its own choosing (the sponsored Windows floor uses
   * PowerShell). The SDK then neither looks for Git Bash nor rewrites the
   * command for bash, and hands the broker the command text instead of a
   * bash invocation. Unset, the request is the bash one, as always.
   */
  readonly ownsShell?: boolean
  /**
   * Set by a broker that kills everything a command left running once its
   * shell exits, leads its process group, and on SIGTERM gives the command a
   * few seconds to stop. The result of a BACKGROUND command then says so, to a
   * host that asked for exits. Unset promises nothing either way.
   */
  readonly endsWithShell?: boolean
}

/**
 * Where one `runTerminalCommand` call's time went, in milliseconds. Content-free:
 * never the command, its cwd or its output. Reported once per call through
 * `onTiming`; hosts ship it as `terminal_command_timing`.
 */
export type TerminalCommandTiming = {
  platform: NodeJS.Platform
  shell: 'bash' | 'git_bash' | 'broker_shell'
  broker: boolean
  process_type: 'SYNC' | 'BACKGROUND'
  outcome: 'exit' | 'started' | 'timeout' | 'abort' | 'start_error' | 'error'
  exit_code?: number
  /** Entry to just before the shell is started: env merge, scrub, shell lookup. */
  prep_ms?: number
  /** The synchronous start call (spawn or broker.start). */
  start_ms?: number
  /** Shell started to its first stdout/stderr byte. */
  first_output_ms?: number
  /** Entry to the result. */
  total_ms: number
}

/** An `onTiming` that logs the record as the allowlisted Axiom-only event. */
export function logTerminalCommandTiming(
  logger: Logger | undefined,
): ((timing: TerminalCommandTiming) => void) | undefined {
  if (!logger) return undefined
  return (timing) =>
    logger.info(
      { axiomEvent: TERMINAL_COMMAND_TIMING_EVENT, ...timing },
      'Terminal command timing',
    )
}

/**
 * Retains a bounded prefix and suffix while continuing to drain a child
 * process's output. This keeps noisy commands from growing the CLI process to
 * multiple gigabytes before the result is truncated.
 */
export class BoundedOutputBuffer {
  private head = ''
  private tail = ''
  private truncated = false
  private pendingColorSequence = ''
  private readonly headLimit: number
  private readonly tailLimit: number

  constructor(private readonly maxLength: number) {
    if (maxLength < TRUNCATION_MARKER.length) {
      throw new Error('Output limit must fit the truncation marker')
    }
    const retainedLength = Math.max(0, maxLength - TRUNCATION_MARKER.length)
    this.headLimit = Math.ceil(retainedLength / 2)
    this.tailLimit = Math.floor(retainedLength / 2)
  }

  append(value: string): void {
    if (!value) return

    let normalized = this.pendingColorSequence + value
    this.pendingColorSequence = ''
    const incompleteColorSequence = normalized.match(
      INCOMPLETE_COLOR_SEQUENCE_REGEX,
    )?.[0]
    if (
      incompleteColorSequence &&
      incompleteColorSequence.length <= MAX_PENDING_COLOR_SEQUENCE_LENGTH
    ) {
      this.pendingColorSequence = incompleteColorSequence
      normalized = normalized.slice(0, -incompleteColorSequence.length)
    }
    normalized = stripColors(normalized)
    if (!normalized) return

    if (!this.truncated) {
      const combined = this.head + normalized
      if (combined.length <= this.maxLength) {
        this.head = combined
        return
      }

      this.truncated = true
      this.head = combined.slice(0, this.headLimit)
      this.tail = this.tailLimit === 0 ? '' : combined.slice(-this.tailLimit)
      return
    }

    this.tail =
      this.tailLimit === 0
        ? ''
        : (this.tail + normalized).slice(-this.tailLimit)
  }

  get retainedLength(): number {
    return this.head.length + this.tail.length
  }

  format(): string {
    if (!this.truncated) {
      return this.head
    }
    return this.head + TRUNCATION_MARKER + this.tail
  }
}

function killProcessGroup(child: ChildProcess, signal: NodeJS.Signals) {
  if (os.platform() === 'win32' && child.pid) {
    // Node's child.kill() only terminates the direct process on Windows. Since
    // the direct process is Git Bash, killing it first can orphan Bun/Node
    // grandchildren before the later SIGKILL escalation has a tree to find.
    // taskkill snapshots and force-terminates the complete descendant tree.
    const result = spawnSync(
      'taskkill.exe',
      ['/pid', String(child.pid), '/t', '/f'],
      {
        stdio: 'ignore',
        windowsHide: true,
        timeout: 5_000,
      },
    )
    if (!result.error && result.status === 0) return
  }

  if (os.platform() !== 'win32' && child.pid) {
    try {
      // Negative pid signals the whole process group.
      process.kill(-child.pid, signal)
      return
    } catch {
      // Process group may already be gone; fall back to a direct kill.
    }
  }
  try {
    child.kill(signal)
  } catch {}
}

function isProcessGroupAlive(child: ChildProcess): boolean {
  if (!child.pid) return false
  if (os.platform() === 'win32') {
    return child.exitCode === null && child.signalCode === null
  }
  try {
    // Signal 0 checks for any remaining member without changing its state.
    process.kill(-child.pid, 0)
    return true
  } catch {
    return false
  }
}

async function waitForProcessExit(
  isAlive: () => boolean,
  timeoutMs: number,
  { unref = false }: { unref?: boolean } = {},
): Promise<boolean> {
  const deadline = Date.now() + timeoutMs
  while (isAlive() && Date.now() < deadline) {
    await new Promise<void>((resolve) => {
      const pollTimer = setTimeout(resolve, PROCESS_EXIT_POLL_MS)
      if (unref) pollTimer.unref?.()
    })
  }
  return !isAlive()
}

// Children are spawned detached on POSIX (own process group) so that abort and
// timeout can kill the whole tree. That also detaches them from this process's
// lifetime, so sweep any still-running children when this process exits.
const liveChildren = new Set<TerminalCommandProcess>()
let exitSweepInstalled = false

export type ActiveTerminalCommandProcess = {
  pid: number
  processGroupId?: number
}

/**
 * Return the process IDs owned by in-flight terminal tools. Commands are
 * started in their own process group on POSIX, where the group ID matches the
 * child PID. No command text or environment is exposed: diagnostics are often
 * pasted into bug reports and those values may contain secrets.
 */
export function getActiveTerminalCommandProcesses(): ActiveTerminalCommandProcess[] {
  forgetEndedBackgroundCommands()
  return Array.from(liveChildren).flatMap((child) => {
    if (!child.pid) return []
    return [
      {
        pid: child.pid,
        ...(os.platform() === 'win32' ? {} : { processGroupId: child.pid }),
      },
    ]
  })
}

function installExitSweep() {
  if (exitSweepInstalled) return
  exitSweepInstalled = true
  process.on('exit', () => {
    for (const child of liveChildren) {
      try {
        child.kill('SIGKILL')
      } catch {}
    }
  })
}

/**
 * Commands run under Git Bash on Windows, where `nul` is not the null device:
 * redirecting to it creates a literal file named "nul" (via an NT path that
 * bypasses the reserved-name check) that Windows tools then refuse to delete.
 * Models frequently emit cmd-style `> nul 2>&1`, so rewrite `nul` redirection
 * targets to /dev/null.
 */
export function rewriteWindowsNulRedirects(command: string): string {
  return command.replace(/([<>]\s*)nul(?![\w.])/gi, '$1/dev/null')
}

/**
 * The error to report for a spawn that failed because `directory` is missing
 * or not a directory, or null for any other failure.
 *
 * Such a spawn fails with an ENOENT that names the executable (`uv_spawn
 * 'C:\Program Files\Git\bin\bash.exe'`, `posix_spawn 'bash'`, ripgrep's path).
 * That reads as the program being missing, and models retried the same call
 * hundreds of times instead of fixing the directory. Checked only after a
 * failure, so a broker's own refusals (a sponsored run's containment) pass
 * through unchanged.
 */
export function missingDirectoryError(
  error: unknown,
  directory: string,
  label: string,
): string | null {
  const code = (error as NodeJS.ErrnoException | null)?.code
  const message = error instanceof Error ? error.message : String(error)
  if (
    code !== 'ENOENT' &&
    code !== 'ENOTDIR' &&
    !/\b(ENOENT|ENOTDIR)\b/.test(message)
  ) {
    return null
  }
  try {
    return statSync(directory).isDirectory()
      ? null
      : `${label} "${directory}" is not a directory.`
  } catch (statError) {
    const statCode = (statError as NodeJS.ErrnoException).code
    return statCode === 'ENOENT' || statCode === 'ENOTDIR'
      ? `${label} "${directory}" does not exist.`
      : null
  }
}

/**
 * `ownerGraceMs`: for an owner that stops commands itself, with its own grace
 * period and SIGKILL. After its `kill`, what the shell left running is not
 * reaped until that long after the latest one, so the reap neither signals it
 * twice nor cuts the grace short; an owner that never finishes is covered by
 * the same reap. A group seen empty is then never signalled again: its id may
 * be another program's. A shell that exits by itself is reaped as without it.
 */
export function spawnDirectTerminalCommand(
  request: TerminalCommandSpawnRequest,
  { ownerGraceMs }: { ownerGraceMs?: number } = {},
): TerminalCommandProcess {
  const child: ChildProcessWithoutNullStreams = spawn(
    request.executable,
    request.args,
    {
      cwd: request.cwd,
      env: request.env,
      stdio: 'pipe',
      // The direct SDK runner owns a process group. Interactive hosts should
      // provide a broker instead, so the shell never shares their console.
      // POSIX only: on Windows `detached` means DETACHED_PROCESS, a shell with
      // no console at all, so the first console program under it (node.exe,
      // npm's cmd.exe) gets a new, visible window. Undetached with piped stdio
      // and windowsHide, the shell gets a hidden console its whole tree
      // shares. Windows kills the tree with taskkill /T, not a process group.
      detached: os.platform() !== 'win32',
      windowsHide: true,
    },
  )
  const closed = new Promise<number | null>((resolve, reject) => {
    child.once('error', reject)
    child.once('close', resolve)
  })
  let ownerKilledAt: number | undefined
  let emptied = false
  const isAlive = () => {
    if (ownerGraceMs === undefined) return isProcessGroupAlive(child)
    emptied ||= !isProcessGroupAlive(child)
    return !emptied
  }
  const completion = closed.then(async (exitCode) => {
    if (os.platform() === 'win32' || !isAlive()) {
      return exitCode
    }

    if (ownerGraceMs !== undefined) {
      // Asked again after each wait: a later kill starts the grace over.
      while (
        ownerKilledAt !== undefined &&
        Date.now() - ownerKilledAt < ownerGraceMs
      ) {
        const left = ownerKilledAt + ownerGraceMs - Date.now()
        if (await waitForProcessExit(isAlive, left)) return exitCode
      }
    }

    // SYNC commands do not transfer ownership of background descendants. Reap
    // anything the shell detached after it reported successful completion,
    // without making an infinite-timeout terminal tool wait forever.
    killProcessGroup(child, 'SIGTERM')
    if (await waitForProcessExit(isAlive, KILL_ESCALATION_MS)) return exitCode

    killProcessGroup(child, 'SIGKILL')
    await waitForProcessExit(isAlive, KILL_ESCALATION_MS)
    return exitCode
  })

  return {
    pid: child.pid,
    write: data => { child.stdin.write(data) },
    stdout: child.stdout,
    stderr: child.stderr,
    completion,
    kill: (signal) => {
      if (ownerGraceMs !== undefined) {
        if (emptied) return
        ownerKilledAt = Date.now()
      }
      killProcessGroup(child, signal)
    },
    isAlive,
  }
}

export function runTerminalCommand({
  command,
  process_type,
  cwd,
  timeout_seconds,
  env,
  scrubEnvironmentKeys,
  scrubEnvironmentValues,
  signal,
  terminalCommandBroker,
  onTiming,
  onBackgroundCommandExit,
  backgroundWakeNote,
}: {
  command: string
  process_type: 'SYNC' | 'BACKGROUND'
  cwd: string
  timeout_seconds: number
  env?: NodeJS.ProcessEnv
  /** Keys removed after merging the host environment. Used for run-only keys. */
  scrubEnvironmentKeys?: readonly string[]
  scrubEnvironmentValues?: readonly string[]
  signal?: AbortSignal
  terminalCommandBroker?: TerminalCommandBroker
  /** Called once per call with where its time went. Must not throw. */
  onTiming?: (timing: TerminalCommandTiming) => void
  /** See `RunOptions.onBackgroundCommandExit`. Ignored for SYNC commands. */
  onBackgroundCommandExit?: (exit: BackgroundCommandExit) => void
  /** For a host that messages the agent about a BACKGROUND command's end by other means: what its
   *  result says of it, instead of how to poll for it. */
  backgroundWakeNote?: string
}): Promise<CodebuffToolOutput<'run_terminal_command'>> {
  return new Promise((resolve, reject) => {
    const enteredAt = performance.now()
    let startCalledAt: number | undefined
    let startReturnedAt: number | undefined
    let firstOutputAt: number | undefined
    let timingSent = false
    const isWindows = os.platform() === 'win32'
    const brokerOwnsShell = terminalCommandBroker?.ownsShell === true
    const sendTiming = (
      outcome: TerminalCommandTiming['outcome'],
      exitCode?: number | null,
    ) => {
      if (timingSent || !onTiming) return
      timingSent = true
      const ms = (from: number, to: number) => Math.round(to - from)
      try {
        onTiming({
          platform: os.platform(),
          shell: brokerOwnsShell ? 'broker_shell' : isWindows ? 'git_bash' : 'bash',
          broker: terminalCommandBroker !== undefined,
          process_type,
          outcome,
          ...(typeof exitCode === 'number' ? { exit_code: exitCode } : {}),
          ...(startCalledAt !== undefined
            ? { prep_ms: ms(enteredAt, startCalledAt) }
            : {}),
          ...(startCalledAt !== undefined && startReturnedAt !== undefined
            ? { start_ms: ms(startCalledAt, startReturnedAt) }
            : {}),
          ...(startReturnedAt !== undefined && firstOutputAt !== undefined
            ? { first_output_ms: ms(startReturnedAt, firstOutputAt) }
            : {}),
          total_ms: ms(enteredAt, performance.now()),
        })
      } catch {
        // Telemetry never changes a command's result.
      }
    }
    const processEnv = {
      ...getSystemProcessEnv(),
      ...(env ?? {}),
    } as NodeJS.ProcessEnv
    for (const key of scrubEnvironmentKeys ?? []) delete processEnv[key]
    for (const [key, value] of Object.entries(processEnv)) {
      if (
        value !== undefined &&
        scrubEnvironmentValues?.some((secret) => value.trim() === secret.trim())
      ) {
        delete processEnv[key]
      }
    }
    if (isWindows) {
      // Preserve other MSYS options while preventing Git Bash descendants from
      // allocating a ConPTY despite the detached/hidden process flags.
      processEnv.MSYS = [processEnv.MSYS, 'disable_pcon']
        .filter(Boolean)
        .join(' ')
      // Piped Python output is cp1252 on Windows, so printing ✓ or an emoji
      // raises UnicodeEncodeError; a value the user set wins.
      processEnv.PYTHONIOENCODING ??= 'utf-8'
    }

    const resolveAbortedBeforeSpawn = () => {
      sendTiming('abort')
      resolve([
        {
          type: 'json',
          value: {
            command,
            message: 'Command cancelled: the run was aborted by the user.',
          },
        },
      ])
    }

    if (signal?.aborted) {
      resolveAbortedBeforeSpawn()
      return
    }

    let shell: string
    let shellArgs: string[]

    if (brokerOwnsShell) {
      // The broker picks the shell and gets the command text itself. Nothing
      // here may run: an empty executable is what a broker that forgot it
      // owns the shell would try to spawn, and that fails rather than runs.
      shell = ''
      shellArgs = []
    } else if (isWindows) {
      command = rewriteWindowsNulRedirects(command)
      const bashPath = findWindowsBash(processEnv)
      if (!bashPath) {
        sendTiming('start_error')
        reject(createWindowsBashNotFoundError())
        return
      }
      shell = bashPath
      shellArgs = ['-c']
    } else {
      shell = 'bash'
      shellArgs = ['-c']
    }

    // Resolve cwd to absolute path
    const resolvedCwd = path.resolve(cwd)
    const missingCwd = (error: unknown) =>
      missingDirectoryError(error, resolvedCwd, 'Working directory')
    const spawnFailure = (error: unknown, prefix: string) =>
      new Error(
        missingCwd(error) ??
          `${prefix}: ${error instanceof Error ? error.message : String(error)}`,
      )

    let childProcess: TerminalCommandProcess
    try {
      const request: TerminalCommandSpawnRequest = brokerOwnsShell
        ? {
            executable: shell,
            args: [],
            cwd: resolvedCwd,
            env: processEnv,
            command,
          }
        : {
            executable: shell,
            args: [...shellArgs, command],
            cwd: resolvedCwd,
            env: processEnv,
          }
      startCalledAt = performance.now()
      if (process_type === 'BACKGROUND') {
        startBackgroundCommand(
          request,
          command,
          signal,
          terminalCommandBroker,
          onBackgroundCommandExit,
          backgroundWakeNote,
        ).then(
          (output) => {
            sendTiming('started')
            resolve(output)
          },
          (error) => {
            sendTiming('start_error')
            const missing = missingCwd(error)
            reject(missing ? new Error(missing) : error)
          },
        )
        return
      }
      childProcess = terminalCommandBroker
        ? terminalCommandBroker.start(request)
        : spawnDirectTerminalCommand(request)
      startReturnedAt = performance.now()
    } catch (error) {
      sendTiming('start_error')
      reject(
        spawnFailure(
          error,
          terminalCommandBroker
            ? 'Failed to start terminal command broker'
            : 'Failed to spawn command',
        ),
      )
      return
    }

    liveChildren.add(childProcess)
    installExitSweep()

    let childLifecycleFinished = false
    const finishTrackingChild = () => {
      if (childLifecycleFinished) return
      childLifecycleFinished = true
      liveChildren.delete(childProcess)
    }

    const stdout = new BoundedOutputBuffer(COMMAND_OUTPUT_LIMIT)
    const stderr = new BoundedOutputBuffer(COMMAND_OUTPUT_LIMIT)
    let timer: NodeJS.Timeout | null = null
    let sigkillTimer: NodeJS.Timeout | null = null
    let processFinished = false

    const killChildProcess = () => {
      try {
        childProcess.kill('SIGTERM')
      } catch {}
      // Escalate in case the command traps or ignores SIGTERM.
      sigkillTimer = setTimeout(async () => {
        if (childProcess.isAlive()) {
          try {
            childProcess.kill('SIGKILL')
          } catch {}
        }
        // A zombie-visible group or faulty broker can remain "alive" forever.
        // Stop retaining it after a bounded post-kill observation window.
        await waitForProcessExit(
          () => childProcess.isAlive(),
          KILL_ESCALATION_MS,
          { unref: true },
        )
        sigkillTimer = null
        finishTrackingChild()
      }, KILL_ESCALATION_MS)
      sigkillTimer.unref?.()
    }

    // An abort or a timeout ends the command but keeps what it printed: that is
    // the only record of how far it got. A timeout used to reject and lose it,
    // so the model started the same build over with nothing to read (11-26).
    const stopWith = (outcome: 'abort' | 'timeout', message: string) => {
      processFinished = true
      if (timer) clearTimeout(timer)
      signal?.removeEventListener('abort', onAbort)
      killChildProcess()
      sendTiming(outcome)
      resolve([
        {
          type: 'json',
          value: {
            command,
            stdout: stdout.format(),
            ...(stderr.retainedLength > 0 ? { stderr: stderr.format() } : {}),
            message,
          },
        },
      ])
      // The result is already settled; stop buffering output from a child
      // that may linger through the SIGTERM grace period.
      childProcess.stdout.destroy()
      childProcess.stderr.destroy()
    }
    const onAbort = () => {
      if (processFinished) return
      stopWith(
        'abort',
        'Command interrupted: the run was aborted by the user and the process was killed before it completed.',
      )
    }
    signal?.addEventListener('abort', onAbort, { once: true })
    if (signal?.aborted) {
      onAbort()
    }

    // Set up timeout if timeout_seconds >= 0 (infinite timeout when < 0)
    if (timeout_seconds >= 0 && !processFinished) {
      timer = setTimeout(() => {
        if (!processFinished)
          stopWith(
            'timeout',
            `Command timed out after ${timeout_seconds} seconds. ${COMMAND_TIMEOUT_HINT}`,
          )
      }, timeout_seconds * 1000)
    }

    // Collect stdout
    childProcess.stdout.on('data', (data: Buffer) => {
      firstOutputAt ??= performance.now()
      stdout.append(data.toString())
    })

    // Collect stderr
    childProcess.stderr.on('data', (data: Buffer) => {
      firstOutputAt ??= performance.now()
      stderr.append(data.toString())
    })

    // Handle process completion
    childProcess.completion
      .then((exitCode) => {
        if (sigkillTimer) {
          // A process can exit while a descendant ignores SIGTERM. Preserve
          // bounded escalation and tracking while cleanup is still active.
          if (!childProcess.isAlive()) {
            clearTimeout(sigkillTimer)
            sigkillTimer = null
            finishTrackingChild()
          }
        } else {
          finishTrackingChild()
        }

        if (processFinished) return
        processFinished = true

        if (timer) {
          clearTimeout(timer)
        }
        signal?.removeEventListener('abort', onAbort)

        const truncatedStdout = stdout.format()
        const truncatedStderr = stderr.format()

        // A broker that owns the shell runs PowerShell (the sponsored Windows
        // floor); every other command runs in bash, on Windows too.
        const hint = shellMismatchHint({
          platform: os.platform(),
          shell: brokerOwnsShell ? 'powershell' : 'bash',
          command,
          stdout: truncatedStdout,
          stderr: truncatedStderr,
          exitCode,
        })

        const combinedOutput = {
          command,
          stdout: truncatedStdout,
          ...(truncatedStderr ? { stderr: truncatedStderr } : {}),
          ...(exitCode !== null ? { exitCode } : {}),
          ...(hint ? { hint } : {}),
        }

        sendTiming('exit', exitCode)
        resolve([{ type: 'json', value: combinedOutput }])
      })
      .catch((error: unknown) => {
        const wasFinished = processFinished
        processFinished = true

        if (timer) {
          clearTimeout(timer)
        }
        signal?.removeEventListener('abort', onAbort)

        if (childProcess.isAlive()) {
          if (!sigkillTimer) killChildProcess()
        } else {
          finishTrackingChild()
        }

        if (wasFinished) return

        sendTiming('error')
        reject(
          spawnFailure(
            error,
            terminalCommandBroker
              ? 'Terminal command broker failed'
              : childProcess.pid
                ? 'Terminal command process failed'
                : 'Failed to spawn command',
          ),
        )
      })
  })
}

const backgroundCommands = new Map<
  TerminalCommandProcess,
  {
    signal?: AbortSignal
    onAbort: () => void
    transferable: boolean
    /** Its end is no longer ours to report (see `onBackgroundCommandExit`). */
    stopWatching: () => void
  }
>()

/** Transfer direct background processes to an isolated environment's owner.
 * Use only after a successful run when that owner guarantees later teardown.
 * Broker-owned processes cannot outlive their broker. Other runs are untouched.
 */
export function releaseBackgroundTerminalCommands(signal: AbortSignal): void {
  for (const [child, entry] of backgroundCommands) {
    if (entry.signal !== signal || !entry.transferable) continue
    signal.removeEventListener('abort', entry.onAbort)
    entry.stopWatching()
    liveChildren.delete(child)
    backgroundCommands.delete(child)
  }
}

/**
 * Report a background command's end once: when its shell has exited AND its
 * process group is gone. `nohup server &` leaves the group running, so the
 * shell's exit alone says nothing about the server. On Windows there is no
 * group to ask, so a direct command is reported when its shell exits.
 */
function watchBackgroundCommandEnd(
  isAlive: () => boolean,
  report: (exitCode: number | null) => void,
): { shellExited: (exitCode: number | null) => void; stop: () => void } {
  let done = false
  let timer: ReturnType<typeof setTimeout> | undefined
  const stop = () => {
    done = true
    if (timer) clearTimeout(timer)
  }
  return {
    stop,
    shellExited: (exitCode) => {
      const deadline = Date.now() + BACKGROUND_GROUP_WATCH_MAX_MS
      const check = (nextMs: number) => {
        if (done) return
        if (!isAlive()) {
          stop()
          try {
            report(exitCode)
          } catch {
            // A host's handler never changes a command's result.
          }
        } else if (Date.now() > deadline) stop()
        else {
          timer = setTimeout(() => check(BACKGROUND_GROUP_POLL_MS), nextMs)
          timer.unref?.()
        }
      }
      check(BACKGROUND_GROUP_FIRST_POLL_MS)
    },
  }
}

/**
 * A background command whose shell exits while its process group lives on
 * (`nohup server &`, how agents start dev servers) stays tracked past `finish`,
 * and nothing looks at it again once that group ends. Desktop's helper census
 * counted every such command ever started as live, so about 3% of macOS and
 * Linux installs reported a process flood each day. Forget the ones whose
 * group is gone.
 */
function forgetEndedBackgroundCommands(): void {
  for (const [child, entry] of backgroundCommands) {
    if (child.isAlive()) continue
    entry.signal?.removeEventListener('abort', entry.onAbort)
    liveChildren.delete(child)
    backgroundCommands.delete(child)
  }
}

/** What a BACKGROUND command's result says when the host sends its end (`onBackgroundCommandExit`). */
const EXIT_MESSAGE_NOTE =
  'Do not wait or poll for it: once it and everything it started have ended, and the turn is over, this host sends the main agent its exit code and log paths as a new message, as long as the app and this session stay open. With nothing else left to do, the main agent ends its turn now; a subagent gets no message, and reports the command as still running.'

async function startBackgroundCommand(
  request: TerminalCommandSpawnRequest,
  command: string,
  signal?: AbortSignal,
  broker?: TerminalCommandBroker,
  onExit?: (exit: BackgroundCommandExit) => void,
  wakeNote: string | undefined = onExit && EXIT_MESSAGE_NOTE,
): Promise<CodebuffToolOutput<'run_terminal_command'>> {
  const logDirectory = mkdtempSync(path.join(os.tmpdir(), 'codebuff-process-'))
  const stdoutPath = path.join(logDirectory, 'stdout.log')
  const stderrPath = path.join(logDirectory, 'stderr.log')
  let child: TerminalCommandProcess
  if (broker) {
    // Keep the host's execution boundary, including sponsored-run guards.
    writeFileSync(stdoutPath, '', { mode: 0o600 })
    writeFileSync(stderrPath, '', { mode: 0o600 })
    child = broker.start(request)
    for (const [stream, file] of [
      [child.stdout, stdoutPath],
      [child.stderr, stderrPath],
    ] as const) {
      const output = new BoundedOutputBuffer(COMMAND_OUTPUT_LIMIT)
      stream.on('data', (data: Buffer) => {
        output.append(data.toString())
        try {
          writeFileSync(file, output.format())
        } catch {
          /* disk unavailable */
        }
      })
    }
  } else {
    // Real files rather than pipes allow a sandbox owner to retain the service
    // after the SDK exits. Logs are private and remain available for inspection.
    const out = openSync(stdoutPath, 'w', 0o600)
    let err: number | undefined
    let process: ChildProcess
    try {
      err = openSync(stderrPath, 'w', 0o600)
      process = spawn(request.executable, request.args, {
        cwd: request.cwd,
        env: request.env,
        stdio: ['ignore', out, err],
        detached: true,
        windowsHide: true,
      })
    } finally {
      closeSync(out)
      if (err !== undefined) closeSync(err)
    }
    const completion = new Promise<number | null>((resolve, reject) => {
      process.once('error', reject)
      process.once('close', resolve)
    })
    // Install the rejection handler before awaiting spawn success.
    completion.catch(() => {})
    await new Promise<void>((resolve, reject) => {
      process.once('spawn', resolve)
      process.once('error', reject)
    })
    process.unref()
    child = {
      pid: process.pid,
      stdout: NodeReadable.from([]),
      stderr: NodeReadable.from([]),
      completion,
      kill: (signal) => killProcessGroup(process, signal),
      isAlive: () => isProcessGroupAlive(process),
    }
  }
  if (!child.pid) {
    child.completion.catch(() => {})
    child.kill('SIGKILL')
    throw new Error('Background command started without a process ID')
  }
  const startedAt = Date.now()
  const watch = onExit
    ? watchBackgroundCommandEnd(() => child.isAlive(), (exitCode) =>
        onExit({
          processId: child.pid!,
          command,
          startedAt,
          exitCode,
          stdoutPath,
          stderrPath,
        }),
      )
    : undefined
  const onAbort = () => {
    // Before the kill: `finish` still runs when the killed child closes.
    watch?.stop()
    try {
      child.kill('SIGKILL')
    } catch {
      /* already exited */
    }
    liveChildren.delete(child)
    backgroundCommands.delete(child)
  }
  liveChildren.add(child)
  installExitSweep()
  backgroundCommands.set(child, {
    signal,
    onAbort,
    transferable: !broker,
    stopWatching: () => watch?.stop(),
  })
  signal?.addEventListener('abort', onAbort, { once: true })
  if (signal?.aborted) onAbort()
  const finish = (exitCode: number | null, error?: unknown) => {
    try {
      writeFileSync(
        path.join(logDirectory, 'exit.json'),
        JSON.stringify({
          exitCode,
          ...(error ? { error: String(error) } : {}),
        }),
        { mode: 0o600 },
      )
    } catch {
      /* diagnostic only */
    }
    // A shell can exit before descendants. Keep ownership until abort/exit.
    if (!child.isAlive()) {
      signal?.removeEventListener('abort', onAbort)
      liveChildren.delete(child)
      backgroundCommands.delete(child)
    }
    watch?.shellExited(exitCode)
  }
  child.completion.then(
    (code) => finish(code),
    (error) => finish(null, error),
  )
  return [
    {
      type: 'json',
      value: {
        command,
        processId: child.pid!,
        backgroundProcessStatus: signal?.aborted ? 'error' : 'running',
        stdoutPath,
        stderrPath,
        message: signal?.aborted
          ? 'Background command cancelled: the run was aborted.'
          : wakeNote
            ? `Started background command. Its logs are at ${stdoutPath} and ${stderrPath}; starting is not proof of success. ${wakeNote} Check on it in this turn only if this turn's own work needs it, such as a server being ready or a result to act on now: when its shell exits, ${path.join(logDirectory, 'exit.json')} is written with the exit code. Use subsequent terminal calls to inspect or stop PID ${child.pid}.${onExit && broker?.endsWithShell ? ` Anything it left running with & is killed when its shell exits, so run a server in the foreground of this command. To stop it, use \`kill ${child.pid}\`: it gets up to 10 seconds to shut down, then it and what it started are killed.` : ''}`
            : `Started background command. Check readiness and logs at ${stdoutPath} and ${stderrPath}; starting is not proof of success. When its shell exits, ${path.join(logDirectory, 'exit.json')} is written with the exit code: to wait for it, poll for that file in a bounded loop instead of sleeping a fixed time. Use subsequent terminal calls to inspect or stop PID ${child.pid}.`,
      },
    },
  ]
}

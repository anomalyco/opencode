import { resetTerminalTitle } from './terminal-title'
import { stopActiveRun } from './active-run'
import { getCliEnv } from './env'
import { exitCliCleanly, registerExitCleanup } from './exit-cleanly'
import { recordFatalCrashSync } from './fatal-crash-report'
import { holdsLiveFreebuffSlot } from './freebuff-session-api'
import { isProcessAlive } from './freebuff-session-relaunch'
import { isLauncherUpdateTermination } from './launcher-update-restart'
import { logger } from './logger'
import { flushLiveChatState } from './run-state-storage'
import { reportFatalErrorSync, writeTerminalControlSync } from './terminal-io'
import { TERMINAL_RESET_SEQUENCES } from './terminal-reset-sequences'
import { isTerminalGoneError } from './terminal-gone'
import { stopTerminalWatchdog } from './terminal-watchdog'
import { useFreebuffSessionStore } from '../state/freebuff-session-store'

import type { CliRenderer } from '@opentui/core'

/**
 * Signals on which OpenTUI itself destroys the renderer: its defaults WITHOUT
 * SIGPIPE. OpenTUI's handler only calls destroy(), so a SIGPIPE — a write to a
 * pipe whose reader is gone, which Bun otherwise ignores and reports as EPIPE —
 * tore the whole UI down and left the process running behind a dead screen.
 * Worse, destroy() removes the listener, and with no listener left Bun falls
 * back to the default action: the next broken-pipe write killed the CLI on the
 * spot (exit 141) with no cleanup. SIGPIPE is ignored explicitly below; every
 * other signal here also runs our exit path (installProcessCleanupHandlers).
 */
export const CLI_RENDERER_EXIT_SIGNALS: NodeJS.Signals[] = [
  'SIGINT',
  'SIGTERM',
  'SIGQUIT',
  'SIGABRT',
  'SIGHUP',
  'SIGBREAK',
  'SIGBUS',
]

let renderer: CliRenderer | null = null

/** Give a local terminal workflow exclusive input (including masked credential prompts). */
export async function withSuspendedRenderer<T>(run: () => Promise<T>): Promise<T> {
  const active = renderer
  active?.suspend()
  try {
    return await run()
  } finally {
    if (active && !active.isDestroyed) active.resume()
  }
}

let handlersInstalled = false
let cleanupStarted = false
let stdoutErrorsIgnored = false

/** The reset's fallback write is best-effort: on a terminal that is gone the
 *  stream reports EIO a tick later, which with no listener is an uncaught
 *  exception. We are exiting; there is nothing to do about it. */
function ignoreStdoutErrors(): void {
  if (stdoutErrorsIgnored) return
  stdoutErrorsIgnored = true
  process.stdout.on('error', () => {})
}

/**
 * Reset terminal state by writing escape sequences to the controlling terminal.
 * This is called after renderer.destroy() so buffered renderer output cannot
 * land on the restored main screen after the reset.
 *
 * This is especially important on Windows where signals like SIGTERM and SIGHUP
 * don't work, so we rely on the 'exit' event which is guaranteed to run.
 */
function resetTerminalState(): boolean {
  try {
    if (process.stdin.isTTY && process.stdin.setRawMode) {
      process.stdin.setRawMode(false)
    }
  } catch {
    // Ignore errors - stdin may already be closed
  }
  try {
    // Reset terminal title to default
    resetTerminalTitle()
    if (!process.stdout.isTTY) return true

    const resetCompletedSynchronously = writeTerminalControlSync(
      TERMINAL_RESET_SEQUENCES,
    )
    if (!resetCompletedSynchronously) {
      // Best-effort immediate reset. Keep the watchdog armed below so it can
      // retry after this process exits if the buffered write is lost.
      ignoreStdoutErrors()
      process.stdout.write(TERMINAL_RESET_SEQUENCES)
    }
    return resetCompletedSynchronously
  } catch {
    // Ignore errors - stdout may already be closed
    return false
  }
}

/**
 * Destroy OpenTUI before resetting the terminal. destroy() can finalize
 * synchronously or defer until an active frame finishes; in the deferred case,
 * schedule the reset after the destroy event's remaining synchronous work.
 */
function destroyRendererAndResetTerminal(): boolean {
  const activeRenderer = renderer
  renderer = null
  try {
    if (!activeRenderer || activeRenderer.isDestroyed) {
      return resetTerminalState()
    }

    let destroyReturned = false
    let destroyFinalized = false
    activeRenderer.once('destroy', () => {
      destroyFinalized = true
      if (destroyReturned) {
        queueMicrotask(resetTerminalState)
      }
    })

    activeRenderer.destroy()
    destroyReturned = true
    return destroyFinalized ? resetTerminalState() : false
  } catch {
    // A direct reset is still safe if renderer teardown itself failed.
    return resetTerminalState()
  }
}

/**
 * Clean up the renderer by calling destroy().
 * This resets terminal state to prevent garbled output after exit.
 */
function cleanup(): boolean {
  if (cleanupStarted) {
    // The process 'exit' handler deliberately reaches this branch to make the
    // terminal reset the final write, even if destroy was deferred above.
    return resetTerminalState()
  }
  cleanupStarted = true

  // Finalize the active message before reading the live provider. This makes
  // the synchronous flush include the interruption UI and prevents a late
  // SDK callback from continuing to own the chat while shutdown proceeds.
  try {
    stopActiveRun('process-exit')
  } catch {
    // Continue restoring the terminal even if run finalization fails.
  }

  // Persist any in-flight chat state first (synchronous, best-effort) so
  // closing the terminal or killing the process mid-run doesn't lose the turn.
  try {
    flushLiveChatState()
  } catch {
    // Persistence is best-effort during process teardown.
  }

  return destroyRendererAndResetTerminal()
}

/** Restore the terminal, report a fatal error synchronously, and exit. */
export function exitCliWithFatalError(label: string, error: unknown): never {
  // Before teardown, while the store still says whether an hour is live. The
  // next launch ships this as `cli.fatal_crash` (see fatal-crash-report.ts).
  let heldFreebuffSession = false
  try {
    heldFreebuffSession = holdsLiveFreebuffSlot(
      useFreebuffSessionStore.getState().session,
    )
  } catch {}
  recordFatalCrashSync(label, error, { heldFreebuffSession })
  const resetCompletedSynchronously = cleanup() || resetTerminalState()
  if (resetCompletedSynchronously) {
    stopTerminalWatchdog()
  }
  reportFatalErrorSync(label, error)
  process.exit(1)
}

// A signal from OUTSIDE the app — the terminal window closed (SIGHUP), a
// kill/shutdown (SIGTERM), the npm launcher gone — is not the user choosing
// to end their Freebuff hour. It is usually how they get out of a CLI that
// froze or went blank. Ending the hour there was a pure loss: no early-end
// refund settles, and a multi-session (`cli:`) relaunch is never covered by
// the earlier debit, so the next launch bought the same hour again ("the CLI
// crashed ... when manually opened again the Freebucks are deducted"). Keep
// the hour exactly as a crash does: the live record survives, and the next
// launch resumes it (consumeCrashedFreebuffSession). Quitting from inside
// the app (Ctrl+C, /exit) still ends it.
function handleExternalExit(): void {
  try {
    useFreebuffSessionStore.getState().keepSlotForResume()
  } catch {
    // Never let session bookkeeping block the exit.
  }
  void exitCliCleanly()
}

/**
 * The terminal went away (window closed, SSH dropped): a write or read on it
 * fails. Not a crash. Mid-exit, let the exit already running finish;
 * otherwise leave as a closed window does, keeping the hour for resume.
 */
export function exitAfterTerminalGone(): void {
  if (cleanupStarted) return
  handleExternalExit()
}

/**
 * Install process-level signal handlers to ensure terminal cleanup on all exit scenarios.
 * Call this once after creating the renderer in index.tsx.
 *
 * This handles:
 * - SIGTERM (kill)
 * - SIGHUP (terminal hangup)
 * - SIGINT (Ctrl+C)
 * - release launcher exit
 * - beforeExit / exit events
 * - uncaughtException / unhandledRejection
 *
 * Note: SIGKILL cannot be caught - it's an immediate termination signal.
 */
export function installProcessCleanupHandlers(cliRenderer: CliRenderer): void {
  if (handlersInstalled) return
  handlersInstalled = true
  renderer = cliRenderer
  registerExitCleanup(cleanup)

  const handleExitRequest = () => {
    void exitCliCleanly()
  }

  // A broad `taskkill node.exe` can kill the package's Node launcher without
  // killing its Bun child. Polling avoids Bun's Windows behavior of terminating
  // before JavaScript can handle a broken IPC channel or inherited pipe.
  // Signal 0 starts no process (on Windows it is libuv's OpenProcess exit-code
  // check). The `tasklist` this replaced spawned twice a second, and its spawn
  // failures were 87% of Windows fatal crashes on 0.2.38.
  const launcherPid = Number(getCliEnv().CODEBUFF_LAUNCHER_PID)
  if (
    Number.isInteger(launcherPid) &&
    launcherPid > 0 &&
    launcherPid !== process.pid
  ) {
    const launcherMonitor = setInterval(() => {
      if (isProcessAlive(launcherPid)) return
      clearInterval(launcherMonitor)
      handleExternalExit()
    }, 500)
    launcherMonitor.unref()
  }

  // SIGTERM - Default kill signal (e.g., `kill <pid>`), and the launcher's
  // update restart. For the latter, keep the Freebuff session the user may
  // have just paid for so the relaunched binary resumes it.
  process.on('SIGTERM', () => {
    if (
      process.platform !== 'win32' &&
      isLauncherUpdateTermination({
        launcherPid,
        parentPid: process.ppid,
        isProcessRunning: isProcessAlive,
      })
    ) {
      const { session } = useFreebuffSessionStore.getState()
      useFreebuffSessionStore.getState().keepSlotForRelaunch()
      if (holdsLiveFreebuffSlot(session)) {
        logger.info(
          {
            metric: 'freebuff_session_kept_for_update_restart',
            model: session && 'model' in session ? session.model : undefined,
          },
          '[freebuff-session] launcher update restart; keeping the session for the relaunch',
        )
      }
    }
    handleExternalExit()
  })

  // SIGHUP - Terminal hangup (e.g., closing the terminal window)
  process.on('SIGHUP', handleExternalExit)

  // SIGINT - Ctrl+C
  process.on('SIGINT', handleExitRequest)

  // The rest of OpenTUI's exit signals. Its own handler only destroys the
  // renderer, which without an exit left a live process behind a dead screen.
  for (const signal of ['SIGQUIT', 'SIGABRT', 'SIGBUS'] as const) {
    process.on(signal, handleExternalExit)
  }
  if (process.platform === 'win32') process.on('SIGBREAK', handleExternalExit)

  // A broken pipe is a write error (EPIPE), not a request to quit. Keep a
  // listener for the life of the process: with none, Bun restores the default
  // action and a single SIGPIPE terminates the CLI.
  process.on('SIGPIPE', () => {})

  // beforeExit - Called when the event loop is empty and about to exit
  process.on('beforeExit', () => {
    cleanup()
  })

  // exit - Last chance to run synchronous cleanup code
  process.on('exit', () => {
    // Only silence the external fallback after the final reset bytes were
    // synchronously accepted. If direct terminal access failed, leave it armed
    // to repair the terminal after this process disappears.
    if (cleanup()) {
      stopTerminalWatchdog()
    }
  })

  // uncaughtException - Safety net for unhandled errors
  process.on('uncaughtException', (error) => {
    if (isTerminalGoneError(error)) return exitAfterTerminalGone()
    exitCliWithFatalError('Uncaught exception', error)
  })

  // unhandledRejection - Safety net for unhandled promise rejections
  process.on('unhandledRejection', (reason) => {
    if (isTerminalGoneError(reason)) return exitAfterTerminalGone()
    exitCliWithFatalError('Unhandled rejection', reason)
  })
}

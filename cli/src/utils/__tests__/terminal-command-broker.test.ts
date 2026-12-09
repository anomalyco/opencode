import { describe, expect, test } from 'bun:test'
import { spawn, spawnSync } from 'child_process'
import {
  closeSync,
  existsSync,
  mkdtempSync,
  openSync,
  readdirSync,
  readFileSync,
  rmSync,
} from 'fs'
import type { writeFileSync } from 'fs'
import { tmpdir } from 'os'
import path from 'path'

import { withTimeout } from '@codebuff/common/util/promise'
import {
  getActiveTerminalCommandProcesses,
  runTerminalCommand,
} from '@codebuff/sdk'

import {
  classifyTerminalBrokerFailure,
  createTerminalCommandBroker,
  setTerminalStopsOnSignal,
  isTerminalCommandBrokerInvocation,
  parseProcStat,
  parseProtocol,
  probeTempDirectory,
  protocolPathFromEnv,
  writeProtocolResponse,
} from '../terminal-command-broker'
import { sanitizeWindowsCliVersion } from '../windows-terminal-health'

const brokerFixture = path.join(
  import.meta.dir,
  'fixtures',
  'terminal-command-broker-entry.ts',
)
const brokerOwnerFixture = path.join(
  import.meta.dir,
  'fixtures',
  'terminal-command-broker-owner.ts',
)
const brokerEmptyResponseFixture = path.join(
  import.meta.dir,
  'fixtures',
  'terminal-command-broker-empty-response.ts',
)
const brokerChildFixture = path.join(
  import.meta.dir,
  'fixtures',
  'terminal-command-broker-child.ts',
)
// The broker can close before the OS has reaped the processes it killed.
const PROCESS_REAP_TIMEOUT_MS = 1_000
const READY_TIMEOUT_MS = 5_000
const FAST_STOP_TIMEOUT_MS = 4_000
const STOP_GRACE_LIMIT_MS = 13_000
// Allow both launches in the survivor test, or one launch, stop and reap.
const START_READY_TEST_TIMEOUT_MS = 12_000

function isProcessRunning(pid: number): boolean {
  if (process.platform === 'linux') {
    try {
      const stat = readFileSync(`/proc/${pid}/stat`, 'utf8')
      const commandEnd = stat.lastIndexOf(')')
      if (commandEnd !== -1 && stat[commandEnd + 2] === 'Z') return false
    } catch {
      // The process may have disappeared between checks.
    }
  }
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === 'EPERM'
  }
}

async function waitFor(
  condition: () => boolean,
  timeoutMs: number,
): Promise<boolean> {
  const deadline = Date.now() + timeoutMs
  while (!condition() && Date.now() < deadline) await Bun.sleep(25)
  return condition()
}

function createTestBroker(stopsOnSignal = true) {
  return createTerminalCommandBroker({
    stopsOnSignal: () => stopsOnSignal,
    invocation: () => ({
      executable: process.execPath,
      args: [brokerFixture],
    }),
  })
}

function protocolFilesForThisProcess(): Set<string> {
  const prefix = `freebuff-terminal-command-broker-${process.pid}-`
  return new Set(
    readdirSync(tmpdir()).filter((name) => name.startsWith(prefix)),
  )
}

function stdoutOf(
  result: Awaited<ReturnType<typeof runTerminalCommand>>,
): string {
  const value = result[0].value
  return 'stdout' in value && typeof value.stdout === 'string'
    ? value.stdout
    : ''
}

describe('terminal command broker', () => {
  test('normalizes failures without retaining exception text', () => {
    expect(classifyTerminalBrokerFailure(new Error('Failed to connect'))).toBe(
      'failed_to_connect',
    )
    expect(
      classifyTerminalBrokerFailure(
        Object.assign(new Error('private path must not be retained'), {
          code: 'ENOENT',
        }),
      ),
    ).toBe('enoent')
    expect(classifyTerminalBrokerFailure(new Error('private details'))).toBe(
      'unknown',
    )
    expect(
      classifyTerminalBrokerFailure(
        new Error('terminal command broker protocol response was missing'),
      ),
    ).toBe('protocol_missing')
    expect(sanitizeWindowsCliVersion('0.0.142')).toBe('0.0.142')
    expect(sanitizeWindowsCliVersion('private path/and details')).toBe(
      'unknown',
    )
  })

  test('requires its private environment marker and flag before --', () => {
    expect(
      isTerminalCommandBrokerInvocation(
        ['freebuff', '--terminal-command-broker'],
        { CODEBUFF_TERMINAL_COMMAND_BROKER: '1' },
      ),
    ).toBe(true)
    expect(
      isTerminalCommandBrokerInvocation(
        ['freebuff', '--', '--terminal-command-broker'],
        { CODEBUFF_TERMINAL_COMMAND_BROKER: '1' },
      ),
    ).toBe(false)
    expect(
      isTerminalCommandBrokerInvocation(
        ['freebuff', '--terminal-command-broker'],
        {},
      ),
    ).toBe(false)
    expect(
      isTerminalCommandBrokerInvocation(['freebuff'], {
        CODEBUFF_TERMINAL_COMMAND_BROKER: '1',
      }),
    ).toBe(false)
  })

  test('accepts protocol files only at the constrained temp path', () => {
    const validPath = path.join(
      tmpdir(),
      `freebuff-terminal-command-broker-${process.pid}-${crypto.randomUUID()}.json`,
    )
    expect(
      protocolPathFromEnv({
        CODEBUFF_TERMINAL_COMMAND_BROKER_PROTOCOL: validPath,
      }),
    ).toBe(validPath)
    expect(() =>
      protocolPathFromEnv({
        CODEBUFF_TERMINAL_COMMAND_BROKER_PROTOCOL: path.join(
          tmpdir(),
          'wrong-prefix.json',
        ),
      }),
    ).toThrow('terminal command broker protocol path was invalid')
    expect(() =>
      protocolPathFromEnv({
        CODEBUFF_TERMINAL_COMMAND_BROKER_PROTOCOL: path.join(
          tmpdir(),
          'nested',
          path.basename(validPath),
        ),
      }),
    ).toThrow('terminal command broker protocol path was invalid')
  })

  test('relays stdout, stderr, and the command exit code', async () => {
    const [{ value }] = await runTerminalCommand({
      command: `printf 'OUT'; printf 'ERR' >&2; exit 7`,
      process_type: 'SYNC',
      cwd: process.cwd(),
      timeout_seconds: 10,
      terminalCommandBroker: createTestBroker(),
    })

    expect('stdout' in value ? value.stdout : '').toBe('OUT')
    expect('stderr' in value ? value.stderr : '').toBe('ERR')
    expect('exitCode' in value ? value.exitCode : null).toBe(7)
  })

  test('runs commands through the production development entrypoint', async () => {
    const result = await runTerminalCommand({
      command: `printf 'DEFAULT_ENTRYPOINT_OK'`,
      process_type: 'SYNC',
      cwd: process.cwd(),
      timeout_seconds: 10,
      terminalCommandBroker: createTerminalCommandBroker(),
    })

    expect(stdoutOf(result)).toBe('DEFAULT_ENTRYPOINT_OK')
  })

  test('removes the one-shot protocol file after completion', async () => {
    const before = protocolFilesForThisProcess()

    const result = await runTerminalCommand({
      command: `printf 'NO_PROTOCOL_LEAK'`,
      process_type: 'SYNC',
      cwd: process.cwd(),
      timeout_seconds: 10,
      terminalCommandBroker: createTestBroker(),
    })

    expect(stdoutOf(result)).toBe('NO_PROTOCOL_LEAK')
    expect(protocolFilesForThisProcess()).toEqual(before)
  })

  test('isolates overlapping commands so one cancellation does not affect the other', async () => {
    const failures: Array<{ stage: string; failureCode: string }> = []
    const existing = new Set(
      getActiveTerminalCommandProcesses().map(({ pid }) => pid),
    )
    const firstAbort = new AbortController()
    const broker = createTerminalCommandBroker({
      invocation: () => ({
        executable: process.execPath,
        args: [brokerFixture],
      }),
      reportFailure: (failure) => failures.push(failure),
    })
    const first = runTerminalCommand({
      command: `printf 'FIRST_STARTED'; while :; do sleep 1; done`,
      process_type: 'SYNC',
      cwd: process.cwd(),
      timeout_seconds: 30,
      signal: firstAbort.signal,
      terminalCommandBroker: broker,
    })
    const second = runTerminalCommand({
      command: `sleep 1; printf 'SECOND_DONE'`,
      process_type: 'SYNC',
      cwd: process.cwd(),
      timeout_seconds: 10,
      terminalCommandBroker: broker,
    })

    expect(
      getActiveTerminalCommandProcesses().filter(
        ({ pid }) => !existing.has(pid),
      ),
    ).toHaveLength(2)
    firstAbort.abort()

    const [firstResult, secondResult] = await Promise.all([first, second])
    expect(firstResult[0].value).toMatchObject({
      message: expect.stringContaining('aborted by the user'),
    })
    expect(stdoutOf(secondResult)).toBe('SECOND_DONE')
    expect(failures).toEqual([])
  })

  test('surfaces helper startup failures instead of falling back to the console', async () => {
    const failures: Array<{ stage: string; failureCode: string }> = []
    const broker = createTerminalCommandBroker({
      invocation: () => {
        throw new Error('helper executable is unavailable')
      },
      reportFailure: (failure) => failures.push(failure),
    })

    await expect(
      runTerminalCommand({
        command: `printf 'must not run'`,
        process_type: 'SYNC',
        cwd: process.cwd(),
        timeout_seconds: 10,
        terminalCommandBroker: broker,
      }),
    ).rejects.toThrow(
      'Failed to start terminal command broker: helper executable is unavailable\n\nRestart Freebuff and try again.',
    )
    expect(failures).toEqual([{ stage: 'spawn', failureCode: 'unknown' }])
  })

  test('contains an asynchronous spawn error when the helper is missing', async () => {
    const failures: Array<{ stage: string; failureCode: string }> = []
    const broker = createTerminalCommandBroker({
      invocation: () => ({
        executable: path.join(
          tmpdir(),
          `missing-freebuff-broker-${crypto.randomUUID()}`,
        ),
        args: [],
      }),
      reportFailure: (failure) => failures.push(failure),
    })

    await expect(
      runTerminalCommand({
        command: `printf 'must not run'`,
        process_type: 'SYNC',
        cwd: process.cwd(),
        timeout_seconds: 10,
        terminalCommandBroker: broker,
      }),
    ).rejects.toThrow('Terminal command broker failed:')

    // Bun reports this asynchronously after spawn() returns a child handle.
    await Bun.sleep(0)
    expect(failures).toEqual([{ stage: 'completion', failureCode: 'enoent' }])
  })

  test('adds recovery guidance when spawning the helper throws', async () => {
    const broker = createTerminalCommandBroker({
      invocation: () => ({ executable: '\0', args: [] }),
    })

    await expect(
      runTerminalCommand({
        command: `printf 'must not run'`,
        process_type: 'SYNC',
        cwd: process.cwd(),
        timeout_seconds: 10,
        terminalCommandBroker: broker,
      }),
    ).rejects.toThrow('Restart Freebuff and try again.')
  })

  test('adds recovery guidance when the helper exits before responding', async () => {
    const failures: Array<{ stage: string; failureCode: string }> = []
    const broker = createTerminalCommandBroker({
      invocation: () => ({
        executable: process.execPath,
        args: [
          path.join(
            tmpdir(),
            `missing-freebuff-entry-${crypto.randomUUID()}.ts`,
          ),
        ],
      }),
      reportFailure: (failure) => failures.push(failure),
    })

    let failureMessage = ''
    try {
      await runTerminalCommand({
        command: `printf 'must not run'`,
        process_type: 'SYNC',
        cwd: process.cwd(),
        timeout_seconds: 10,
        terminalCommandBroker: broker,
      })
    } catch (error) {
      failureMessage = error instanceof Error ? error.message : String(error)
    }

    expect(failureMessage).toContain('Terminal command broker failed:')
    expect(failureMessage).toContain('Restart Freebuff and try again.')
    expect(failures).toEqual([
      { stage: 'completion', failureCode: 'protocol_missing' },
    ])
  })

  test('never surfaces a raw JSON parse error for an empty or cut-off result', () => {
    for (const value of ['', '  \n', '{"ok":true,"exitCo']) {
      let message = ''
      try {
        parseProtocol(value)
      } catch (error) {
        message = error instanceof Error ? error.message : String(error)
      }
      expect(message).toContain('result file was empty or cut off')
      expect(message).not.toContain('JSON Parse error')
      expect(classifyTerminalBrokerFailure(new Error(message))).toBe(
        'invalid_response',
      )
    }
    expect(parseProtocol('{"ok":true,"exitCode":3}\n')).toEqual({
      ok: true,
      exitCode: 3,
    })
  })

  test('an empty result file from a full temp directory says so, without asking for a restart', async () => {
    const failures: Array<{ stage: string; failureCode: string }> = []
    const before = protocolFilesForThisProcess()
    const broker = createTerminalCommandBroker({
      invocation: () => ({
        executable: process.execPath,
        args: [brokerEmptyResponseFixture],
      }),
      reportFailure: (failure) => failures.push(failure),
      probeTempDir: () => 'The temp directory /tmp is full.',
    })

    let failureMessage = ''
    try {
      await runTerminalCommand({
        command: `printf 'ran'`,
        process_type: 'SYNC',
        cwd: process.cwd(),
        timeout_seconds: 10,
        terminalCommandBroker: broker,
      })
    } catch (error) {
      failureMessage = error instanceof Error ? error.message : String(error)
    }

    expect(failureMessage).toContain('Terminal command broker failed:')
    expect(failureMessage).not.toContain('JSON Parse error')
    expect(failureMessage).toContain('The temp directory /tmp is full.')
    expect(failureMessage).toContain('Freebuff does not need to be restarted.')
    expect(failureMessage).not.toContain('Restart Freebuff and try again.')
    expect(failures).toEqual([
      { stage: 'completion', failureCode: 'invalid_response' },
    ])
    expect(protocolFilesForThisProcess()).toEqual(before)
  })

  test('keeps restart guidance for an empty result when the temp directory is healthy', async () => {
    const broker = createTerminalCommandBroker({
      invocation: () => ({
        executable: process.execPath,
        args: [brokerEmptyResponseFixture],
      }),
      reportFailure: () => {},
      probeTempDir: () => null,
    })

    await expect(
      runTerminalCommand({
        command: `printf 'ran'`,
        process_type: 'SYNC',
        cwd: process.cwd(),
        timeout_seconds: 10,
        terminalCommandBroker: broker,
      }),
    ).rejects.toThrow('Restart Freebuff and try again.')
  })

  test('a failed result write removes the partial file and explains itself on stderr', () => {
    const tempDir = mkdtempSync(path.join(tmpdir(), 'codebuff-broker-enospc-'))
    const protocolPath = path.join(tempDir, 'result.json')
    const diagnostics: string[] = []
    try {
      expect(() =>
        writeProtocolResponse(
          protocolPath,
          { ok: true, exitCode: 0 },
          {
            // Mirror the kernel: the file is created, then the write fails.
            writeFile: ((file: string) => {
              closeSync(openSync(file, 'wx'))
              throw Object.assign(
                new Error('ENOSPC: no space left on device, write'),
                { code: 'ENOSPC' },
              )
            }) as unknown as typeof writeFileSync,
            writeDiagnostic: (line) => diagnostics.push(line),
          },
        ),
      ).toThrow('ENOSPC')
      expect(existsSync(protocolPath)).toBe(false)
      expect(diagnostics.join('')).toContain(
        `could not record this command's result in ${tempDir}: ENOSPC`,
      )
    } finally {
      rmSync(tempDir, { recursive: true, force: true })
    }
  })

  test('probes the temp directory without leaving files behind', () => {
    const tempDir = mkdtempSync(path.join(tmpdir(), 'codebuff-broker-probe-'))
    try {
      expect(probeTempDirectory(tempDir)).toBeNull()
      expect(readdirSync(tempDir)).toEqual([])
      expect(
        probeTempDirectory(path.join(tempDir, 'does-not-exist')),
      ).toContain('could not be written (ENOENT)')
    } finally {
      rmSync(tempDir, { recursive: true, force: true })
    }
  })

  test('does not add broker recovery guidance to a command spawn failure', async () => {
    // Driven through the broker itself: runTerminalCommand reports a missing
    // cwd by its path (the SDK's missingDirectoryError), which would hide the
    // broker's own message for a command it failed to spawn.
    const missingCwd = path.join(
      tmpdir(),
      `missing-freebuff-cwd-${crypto.randomUUID()}`,
    )

    let failureMessage = ''
    try {
      await createTestBroker().start({
        executable: process.execPath,
        args: ['--version'],
        cwd: missingCwd,
        env: { PATH: process.env.PATH ?? '' },
      }).completion
    } catch (error) {
      failureMessage = error instanceof Error ? error.message : String(error)
    }

    expect(failureMessage).toContain('ENOENT')
    expect(failureMessage).not.toContain('Restart Freebuff and try again.')
  })

  test('kills the broker process group after a timeout', async () => {
    if (process.platform === 'win32') return
    const protocolFilesBefore = protocolFilesForThisProcess()
    const existing = new Set(
      getActiveTerminalCommandProcesses().map(({ pid }) => pid),
    )
    const run = runTerminalCommand({
      command: `bash -c 'trap "" TERM; while :; do sleep 1; done'`,
      process_type: 'SYNC',
      cwd: process.cwd(),
      timeout_seconds: 0.05,
      terminalCommandBroker: createTestBroker(),
    })
    const tracked = getActiveTerminalCommandProcesses().find(
      ({ pid }) => !existing.has(pid),
    )
    expect(tracked).toBeDefined()

    // A timeout is a result that says so, so the output printed before it is not
    // thrown away; the process group below is still killed.
    expect(JSON.stringify(await run)).toContain(
      'Command timed out after 0.05 seconds',
    )
    const deadline = Date.now() + 3_000
    while (
      Date.now() < deadline &&
      getActiveTerminalCommandProcesses().some(
        ({ pid }) => pid === tracked!.pid,
      )
    ) {
      await Bun.sleep(25)
    }
    expect(
      getActiveTerminalCommandProcesses().some(
        ({ pid }) => pid === tracked!.pid,
      ),
    ).toBe(false)
    expect(() => process.kill(-tracked!.pid, 0)).toThrow()
    expect(protocolFilesForThisProcess()).toEqual(protocolFilesBefore)
  })

  test('leaves no live background descendants after successful completion', async () => {
    if (process.platform === 'win32') return
    const tempDir = mkdtempSync(path.join(tmpdir(), 'codebuff-broker-child-'))
    const pidFile = path.join(tempDir, 'child.pid')
    try {
      await runTerminalCommand({
        command: `sleep 30 >/dev/null 2>&1 & echo $! > ${JSON.stringify(pidFile)}`,
        process_type: 'SYNC',
        cwd: process.cwd(),
        timeout_seconds: 10,
        terminalCommandBroker: createTestBroker(),
      })

      const childPid = Number(readFileSync(pidFile, 'utf8').trim())
      expect(Number.isInteger(childPid)).toBe(true)
      expect(await waitFor(() => !isProcessRunning(childPid), 3_000)).toBe(true)
    } finally {
      rmSync(tempDir, { recursive: true, force: true })
    }
  })

  test('normal completion does not terminate the broker from the parent process', async () => {
    let parentTerminations = 0
    const broker = createTerminalCommandBroker({
      invocation: () => ({
        executable: process.execPath,
        args: [brokerFixture],
      }),
      terminate: (child, signal) => {
        parentTerminations++
        child.kill(signal)
      },
    })

    const result = await runTerminalCommand({
      command: `printf 'self-reaped'`,
      process_type: 'SYNC',
      cwd: process.cwd(),
      timeout_seconds: 10,
      terminalCommandBroker: broker,
    })

    expect(stdoutOf(result)).toBe('self-reaped')
    expect(parentTerminations).toBe(0)
  })

  /** A command in the broker that says it is ready, then is signalled. */
  const startReady = async (
    command: string,
    {
      stopsOnSignal = true,
      brokerArgs = () => [brokerFixture],
      detached = false,
    }: {
      stopsOnSignal?: boolean
      brokerArgs?: (dir: string) => string[]
      detached?: boolean
    } = {},
  ) => {
    const tempDir = mkdtempSync(path.join(tmpdir(), 'codebuff-broker-stop-'))
    const failures: unknown[] = []
    const started = createTerminalCommandBroker({
      stopsOnSignal: () => stopsOnSignal,
      invocation: () => ({
        executable: process.execPath,
        args: brokerArgs(tempDir),
      }),
      reportFailure: (failure) => failures.push(failure),
    }).start({
      executable: 'bash',
      args: ['-c', `cd ${JSON.stringify(tempDir)}; ${command}`],
      cwd: process.cwd(),
      env: { PATH: process.env.PATH ?? '' },
    })
    let output = ''
    started.stdout.on('data', (data) => (output += data))
    const outcome = started.completion.then(
      (exitCode) => ({ exitCode, error: undefined }),
      (error: Error) => ({ exitCode: undefined, error: error.message }),
    )
    const file = (name: string) => path.join(tempDir, name)
    const cleanup = ({ verifiedStopped = false } = {}) => {
      if (!verifiedStopped) {
        started.kill('SIGKILL')
        const pid =
          detached && existsSync(file('pid'))
            ? Number(readFileSync(file('pid'), 'utf8'))
            : 0
        if (Number.isSafeInteger(pid) && pid > 0) {
          const child = spawnSync(
            'ps',
            ['-ww', '-p', String(pid), '-o', 'args='],
            { encoding: 'utf8' },
          )
          // The detached command keeps this fixture's directory in its argv.
          const args = child.stdout?.trim() ?? ''
          if (
            child.status === 0 &&
            (args.startsWith(`${tempDir} `) || args.endsWith(` ${tempDir}`))
          ) {
            try {
              process.kill(pid, 'SIGKILL')
            } catch {}
          }
        }
      }
      rmSync(tempDir, { recursive: true, force: true })
    }
    try {
      expect(
        await waitFor(() => existsSync(file('ready')), READY_TIMEOUT_MS),
        'broker command did not report ready',
      ).toBe(true)
    } catch (error) {
      cleanup()
      throw error
    }
    return {
      started,
      outcome,
      failures,
      output: () => output,
      file,
      cleanup,
    }
  }
  const posixTest = (
    name: string,
    fn: () => Promise<void>,
    options: Parameters<typeof test>[2] = START_READY_TEST_TIMEOUT_MS,
  ) => (process.platform === 'win32' ? test.skip : test)(name, fn, options)
  const descendants = (root: number): number[] => {
    const rows = spawnSync('ps', ['-A', '-o', 'pid=,ppid='], {
      encoding: 'utf8',
    })
      .stdout.trim()
      .split('\n')
      .map((row) => row.trim().split(/\s+/).map(Number))
    const found = new Set([root])
    for (let before = 0; before !== found.size; ) {
      before = found.size
      for (const [pid, parent] of rows)
        if (found.has(parent!)) found.add(pid!)
    }
    found.delete(root)
    return [...found]
  }

  // `kill <pid>` of the PID the agent was given used to end the broker alone:
  // the command ran on as an orphan and its result was lost.
  for (const [signal, code] of [
    ['SIGTERM', 143],
    ['SIGINT', 130],
    ['SIGHUP', 129],
  ] as const) {
    posixTest(`a plain ${signal} to the broker ends its command`, async () => {
      const run = await startReady('echo $$ > pid; touch ready; sleep 60; echo no')
      try {
        const commandPid = Number(readFileSync(run.file('pid'), 'utf8'))
        const at = Date.now()
        process.kill(run.started.pid!, signal)
        expect(await run.outcome).toEqual({ exitCode: code, error: undefined })
        // Nothing left to wait for: well inside the grace period.
        expect(Date.now() - at).toBeLessThan(1_500)
        expect(
          await waitFor(
            () => !isProcessRunning(commandPid) && !run.started.isAlive(),
            PROCESS_REAP_TIMEOUT_MS,
          ),
        ).toBe(true)
        expect(run.failures).toEqual([])
      } finally {
        run.cleanup()
      }
    })
  }

  posixTest('a stopped command may shut down cleanly, with its own exit code', async () => {
    const run = await startReady(
      `trap 'sleep 0.5; touch clean; echo bye; exit 7' TERM; touch ready; while :; do sleep 0.05; done`,
    )
    try {
      process.kill(run.started.pid!, 'SIGTERM')
      expect(await run.outcome).toEqual({ exitCode: 7, error: undefined })
      expect(existsSync(run.file('clean'))).toBe(true)
      expect(run.output()).toContain('bye')
    } finally {
      run.cleanup()
    }
  })

  posixTest('what the shell started also gets the time to shut down', async () => {
    const run = await startReady(
      `bash -c 'trap "sleep 0.5; touch clean; exit 0" TERM; touch ready; while :; do sleep 0.05; done'; echo after`,
    )
    try {
      process.kill(run.started.pid!, 'SIGTERM')
      expect(await run.outcome).toEqual({ exitCode: 143, error: undefined })
      expect(existsSync(run.file('clean'))).toBe(true)
    } finally {
      run.cleanup()
    }
  })

  // The 10 s grace is the behaviour under test.
  posixTest('a command that ignores TERM is killed after the grace period', async () => {
    const run = await startReady(
      `trap '' TERM; echo $$ > pid; touch ready; while :; do sleep 0.05; done`,
    )
    try {
      const commandPid = Number(readFileSync(run.file('pid'), 'utf8'))
      const at = Date.now()
      // Repeats neither shorten nor extend it.
      process.kill(run.started.pid!, 'SIGTERM')
      await Bun.sleep(300)
      process.kill(run.started.pid!, 'SIGTERM')
      expect(await run.outcome).toEqual({ exitCode: 143, error: undefined })
      expect(Date.now() - at).toBeGreaterThan(9_000)
      expect(Date.now() - at).toBeLessThan(STOP_GRACE_LIMIT_MS)
      expect(
        await waitFor(
          () => !isProcessRunning(commandPid),
          PROCESS_REAP_TIMEOUT_MS,
        ),
      ).toBe(true)
    } finally {
      run.cleanup()
    }
  }, 20_000)

  // A database or a draining server.
  posixTest('a shutdown of 4 s is not cut short', async () => {
    const run = await startReady(
      `trap 'sleep 4; touch clean; exit 0' TERM; touch ready; while :; do sleep 0.05; done`,
    )
    try {
      process.kill(run.started.pid!, 'SIGTERM')
      expect(await run.outcome).toEqual({ exitCode: 0, error: undefined })
      expect(existsSync(run.file('clean'))).toBe(true)
    } finally {
      run.cleanup()
    }
  }, 15_000)

  posixTest('a group kill the shell ends by is one TERM, with time to finish', async () => {
    // The shell dies of the TERM; its child is still shutting down after it.
    const run = await startReady(
      `bash -c 'trap "echo term >> terms" TERM; touch ready; i=0; while [ $i -lt 30 ]; do [ -f terms ] && i=$((i+1)); sleep 0.1; done; touch clean'; echo after`,
    )
    try {
      process.kill(-run.started.pid!, 'SIGTERM')
      expect(await run.outcome).toEqual({ exitCode: 143, error: undefined })
      expect(readFileSync(run.file('terms'), 'utf8')).toBe('term\n')
      expect(existsSync(run.file('clean'))).toBe(true)
    } finally {
      run.cleanup()
    }
  }, 15_000)

  // A shell that takes a moment to end by the group kill: the broker waits for
  // it before adding a TERM. Retried, since a loaded machine can overrun that
  // moment; an unwaited TERM fails every time.
  posixTest(
    'a shell ending shortly after a group kill still gets one TERM',
    async () => {
      const run = await startReady(
        `trap 'sleep 0.06; exit 9' TERM; bash -c 'trap "echo term >> terms" TERM; touch ready; i=0; while [ $i -lt 10 ]; do [ -f terms ] && i=$((i+1)); sleep 0.1; done' & wait`,
      )
      try {
        process.kill(-run.started.pid!, 'SIGTERM')
        expect(await run.outcome).toEqual({ exitCode: 9, error: undefined })
        expect(readFileSync(run.file('terms'), 'utf8')).toBe('term\n')
      } finally {
        run.cleanup()
      }
    },
    { retry: 3, timeout: START_READY_TEST_TIMEOUT_MS },
  )

  const ownGroup = `perl -e 'setpgrp(0, 0) or die $!; exec @ARGV'`
  const readySleep = `bash -c 'echo $$ > pid; touch ready; exec -a "$1" sleep 60' fixture "$PWD"`
  const nestedBrokerArgs = (dir: string) => [
    '-e',
    // If the outside child gets TERM first, let the real shell finish before
    // the broker can signal its group.
    `
      import { existsSync } from 'fs'
      const kill = process.kill.bind(process)
      let groupTermSent = false
      process.kill = (pid, signal) => {
        const result = kill(pid, signal)
        if (signal === 'SIGTERM' && pid === -process.pid) groupTermSent = true
        if (signal === 'SIGTERM' && pid > 0 && !groupTermSent) {
          const deadline = Date.now() + 2_000
          while (!existsSync(${JSON.stringify(path.join(dir, 'after'))}) && Date.now() < deadline) {
            Bun.sleepSync(10)
          }
        }
        return result
      }
      await import(${JSON.stringify(brokerFixture)})
    `,
    '--',
  ]
  const outsiders: Array<
    [name: string, command: string, brokerArgs?: (dir: string) => string[]]
  > = [
    ['its own process group', `${ownGroup} ${readySleep}`],
    [
      'its own group in a nested shell',
      `(${ownGroup} ${readySleep}; echo x)`,
      nestedBrokerArgs,
    ],
    ...(Bun.which('timeout')
      ? ([['timeout', `timeout 60 ${readySleep}`]] as Array<[string, string]>)
      : []),
    ...(Bun.which('setsid')
      ? ([['setsid', `setsid --wait ${readySleep}`]] as Array<[string, string]>)
      : []),
  ]
  for (const [name, command, brokerArgs] of outsiders)
    posixTest(`a plain kill reaches a command under ${name}`, async () => {
      const run = await startReady(`${command}; : > after`, {
        brokerArgs,
        detached: true,
      })
      let verifiedStopped = false
      try {
        const outsidePid = Number(readFileSync(run.file('pid'), 'utf8'))
        const tree = descendants(run.started.pid!)
        expect(tree.length).toBeGreaterThan(1)
        expect(tree).toContain(outsidePid)
        const at = Date.now()
        process.kill(run.started.pid!, 'SIGTERM')
        expect(await withTimeout(run.outcome, FAST_STOP_TIMEOUT_MS)).toEqual({
          exitCode: 143,
          error: undefined,
        })
        expect(existsSync(run.file('after'))).toBe(false)
        expect(Date.now() - at).toBeLessThan(FAST_STOP_TIMEOUT_MS)
        expect(
          await waitFor(
            () => !tree.some(isProcessRunning),
            PROCESS_REAP_TIMEOUT_MS,
          ),
        ).toBe(true)
        verifiedStopped = true
      } finally {
        run.cleanup({ verifiedStopped })
      }
    })

  // The 10 s grace again, for a process only its pid reaches.
  posixTest('one in its own group that ignores TERM is killed at the deadline', async () => {
    const run = await startReady(
      `perl -e 'setpgrp(0, 0) or die $!; $SIG{TERM} = "IGNORE"; open my $pid, ">", "pid" or die $!; print $pid $$; close $pid; open my $ready, ">", "ready" or die $!; close $ready; sleep 60' "$PWD"; echo after`,
      { detached: true },
    )
    let verifiedStopped = false
    try {
      const outsidePid = Number(readFileSync(run.file('pid'), 'utf8'))
      const tree = descendants(run.started.pid!)
      expect(tree).toContain(outsidePid)
      expect(isProcessRunning(outsidePid)).toBe(true)
      const at = Date.now()
      process.kill(run.started.pid!, 'SIGTERM')
      const outcome = await withTimeout(run.outcome, STOP_GRACE_LIMIT_MS)
      expect(outcome.exitCode).toBe(143)
      expect(Date.now() - at).toBeGreaterThan(9_000)
      expect(Date.now() - at).toBeLessThan(STOP_GRACE_LIMIT_MS)
      expect(
        await waitFor(
          () => !tree.some(isProcessRunning),
          PROCESS_REAP_TIMEOUT_MS,
        ),
      ).toBe(true)
      verifiedStopped = true
    } finally {
      run.cleanup({ verifiedStopped })
    }
  }, 20_000)

  // What only an outside stop may do: these two must keep ending as they did.
  posixTest('a process in its own group outlives a normal exit and an owner stop', async () => {
    for (const end of ['exit', 'owner'] as const) {
      const run = await startReady(
        `${ownGroup} ${readySleep} >/dev/null 2>&1 & ${end === 'exit' ? 'while [ ! -f ready ]; do sleep 0.05; done' : 'sleep 60'}`,
        { detached: true },
      )
      try {
        const child = Number(readFileSync(run.file('pid'), 'utf8'))
        if (end === 'owner') {
          run.started.kill('SIGTERM')
          run.started.kill('SIGKILL')
        }
        await run.outcome
        expect([end, isProcessRunning(child)]).toEqual([end, true])
      } finally {
        run.cleanup()
      }
    }
  })

  test('reads a /proc stat line whatever the program is called', () => {
    const line = (state: string) =>
      `42 (a) b (c) ${state} 7 9 9 0 -1 4194304 1 2 3 4 5 6 7 8 20 0 1 0 987654 1 2`
    expect(parseProcStat(line('S'))).toEqual({
      pid: 42,
      parent: 7,
      group: 9,
      start: '987654',
    })
    expect(parseProcStat(line('Z'))).toBeNull()
    expect(parseProcStat('')).toBeNull()
  })

  // The CLI's own abort and timeout signal the group and escalate themselves:
  // the command must get one TERM, and the broker must leave at once.
  posixTest('the owner stopping the group is not answered by the broker', async () => {
    const run = await startReady(
      `trap 'echo term >> terms' TERM; touch ready; while :; do sleep 0.05; done`,
    )
    try {
      run.started.kill('SIGTERM')
      expect(
        await waitFor(() => !isProcessRunning(run.started.pid!), 1_000),
      ).toBe(true)
      await Bun.sleep(400)
      expect(readFileSync(run.file('terms'), 'utf8')).toBe('term\n')
      // Still there for the owner's own KILL.
      expect(run.started.isAlive()).toBe(true)
      run.started.kill('SIGKILL')
      expect((await run.outcome).error).toBeDefined()
      // A killed orphan counts in its group until init reaps it.
      expect(
        await waitFor(() => !run.started.isAlive(), PROCESS_REAP_TIMEOUT_MS),
      ).toBe(true)
    } finally {
      run.cleanup()
    }
  })

  posixTest('a broker killed outright says so, and asks for no restart', async () => {
    const run = await startReady('touch ready; sleep 1')
    try {
      process.kill(run.started.pid!, 'SIGKILL')
      const { error } = await run.outcome
      expect(error).toContain('stopped by SIGKILL')
      expect(error).not.toContain('Restart Freebuff')
    } finally {
      run.cleanup()
    }
  })

  // The command outlives a broker killed outright and holds its pipes: the
  // answer must not wait for the command (GrokBot's FAIL at 4aa8f304).
  posixTest('a broker killed outright while its command runs on settles at once and ends the command', async () => {
    const run = await startReady(
      'trap "" TERM; sleep 60 & echo $! > child; touch ready; while :; do sleep 0.05; done',
    )
    try {
      const childPid = Number(readFileSync(run.file('child'), 'utf8'))
      const killedAt = Date.now()
      process.kill(run.started.pid!, 'SIGKILL')
      const { error } = await run.outcome
      expect(Date.now() - killedAt).toBeLessThan(2_000)
      expect(error).toContain('stopped by SIGKILL')
      expect(error).not.toContain('Restart Freebuff')
      expect(await waitFor(() => !isProcessRunning(childPid), 1_000)).toBe(true)
    } finally {
      run.cleanup()
    }
  })

  // As before wakes: what an account without them gets.
  posixTest('without stops, a plain kill takes the broker alone and asks for a restart', async () => {
    const run = await startReady(
      'echo $$ > pid; trap "touch asked" TERM; touch ready; while :; do sleep 0.05; done',
      { stopsOnSignal: false },
    )
    try {
      const commandPid = Number(readFileSync(run.file('pid'), 'utf8'))
      process.kill(run.started.pid!, 'SIGTERM')
      expect(await waitFor(() => !isProcessRunning(run.started.pid!), 1_000)).toBe(true)
      await Bun.sleep(300)
      expect(isProcessRunning(commandPid)).toBe(true)
      expect(existsSync(run.file('asked'))).toBe(false)
      process.kill(commandPid, 'SIGKILL')
      const { error } = await run.outcome
      expect(error).toContain('protocol response was missing')
      expect(error).toContain('Restart Freebuff')
      expect(run.failures).toHaveLength(1)
    } finally {
      run.cleanup()
    }
  })

  posixTest('without stops, the owner’s signal leaves no marker, and no flag is passed', async () => {
    const before = protocolFilesForThisProcess()
    const run = await startReady('touch ready; sleep 60', { stopsOnSignal: false })
    try {
      const args = spawnSync('ps', ['-o', 'args=', '-p', String(run.started.pid)], { encoding: 'utf8' }).stdout
      expect(args).toContain('terminal-command-broker-entry')
      expect(args).not.toContain('--stops-on-signal')
      run.started.kill('SIGTERM')
      expect([...protocolFilesForThisProcess()].filter((name) => !before.has(name) && name.endsWith('.stop'))).toEqual([])
      expect((await run.outcome).error).toBeDefined()
    } finally {
      run.cleanup()
    }
  })

  posixTest('the CLI’s own broker asks as each command starts, off until told', async () => {
    const broker = createTerminalCommandBroker({
      invocation: () => ({ executable: 'bash', args: ['-c', 'echo "$@"', 'broker'] }),
    })
    const ran = async () => {
      const started = broker.start({ executable: 'true', args: [], cwd: process.cwd(), env: {} })
      let output = ''
      started.stdout.on('data', (data) => (output += data))
      await started.completion.catch(() => {})
      return output.includes('--stops-on-signal')
    }
    expect(await ran()).toBe(false)
    setTerminalStopsOnSignal(() => true)
    expect(await ran()).toBe(true)
    setTerminalStopsOnSignal(() => false)
    expect(await ran()).toBe(false)
  })

  test('reaps its command when the owning CLI process disappears', async () => {
    const tempDir = mkdtempSync(path.join(tmpdir(), 'codebuff-broker-owner-'))
    const brokerPidPath = path.join(tempDir, 'broker.pid')
    const commandPidPath = path.join(tempDir, 'command.pid')
    const owner = spawn(
      process.execPath,
      [
        brokerOwnerFixture,
        brokerFixture,
        brokerChildFixture,
        brokerPidPath,
        commandPidPath,
      ],
      { stdio: 'ignore' },
    )
    const ownerClosed = new Promise<void>((resolve) =>
      owner.once('close', () => resolve()),
    )
    let brokerPid: number | undefined
    let commandPid: number | undefined

    try {
      expect(
        await waitFor(
          () => existsSync(brokerPidPath) && existsSync(commandPidPath),
          5_000,
        ),
      ).toBe(true)
      brokerPid = Number(readFileSync(brokerPidPath, 'utf8'))
      commandPid = Number(readFileSync(commandPidPath, 'utf8'))
      expect(isProcessRunning(brokerPid)).toBe(true)
      expect(isProcessRunning(commandPid)).toBe(true)

      owner.kill('SIGKILL')
      await ownerClosed

      expect(
        await waitFor(
          () => !isProcessRunning(brokerPid!) && !isProcessRunning(commandPid!),
          4_000,
        ),
      ).toBe(true)
    } finally {
      try {
        owner.kill('SIGKILL')
      } catch {}
      if (brokerPid && isProcessRunning(brokerPid)) {
        if (process.platform === 'win32') {
          spawnSync('taskkill.exe', ['/pid', String(brokerPid), '/t', '/f'], {
            stdio: 'ignore',
            windowsHide: true,
          })
        } else {
          try {
            process.kill(-brokerPid, 'SIGKILL')
          } catch {}
        }
      }
      if (commandPid && isProcessRunning(commandPid)) {
        try {
          process.kill(commandPid, 'SIGKILL')
        } catch {}
      }
      rmSync(tempDir, { recursive: true, force: true })
    }
  }, 15_000)
})

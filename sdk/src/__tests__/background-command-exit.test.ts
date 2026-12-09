import { afterEach, describe, expect, test } from 'bun:test'
import {
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'fs'
import { tmpdir } from 'os'
import { dirname, join } from 'path'
import { PassThrough } from 'stream'

import {
  getActiveTerminalCommandProcesses,
  releaseBackgroundTerminalCommands,
  runTerminalCommand,
} from '../tools/run-terminal-command'

import type { BackgroundCommandExit } from '../tools/run-terminal-command'

// Real processes: a host spends a prompt on every exit reported here, so one
// too many (a killed command, a server still running) costs the user a turn.
// Over a second because "never reported" has to outlast the 1 s group poll.
const posixTest = process.platform === 'win32' ? test.skip : test
const PAST_ONE_POLL_MS = 1200
const cleanups: Array<() => void> = []

afterEach(() => {
  for (const cleanup of cleanups.splice(0)) cleanup()
})

const waitFor = async (condition: () => boolean, timeoutMs = 5000) => {
  const deadline = Date.now() + timeoutMs
  while (!condition() && Date.now() < deadline) await Bun.sleep(25)
  return condition()
}

async function start(
  command: string,
  opts: {
    signal?: AbortSignal
    onBackgroundCommandExit?: (exit: BackgroundCommandExit) => void
    backgroundWakeNote?: string
  },
) {
  const [output] = await runTerminalCommand({
    command,
    process_type: 'BACKGROUND',
    cwd: tmpdir(),
    timeout_seconds: 30,
    ...opts,
  })
  if (output?.type !== 'json') throw new Error('Expected JSON')
  const value = output.value as unknown as {
    processId: number
    stdoutPath: string
    message: string
  }
  cleanups.push(() => {
    try {
      process.kill(-value.processId, 'SIGKILL')
    } catch {}
    rmSync(dirname(value.stdoutPath), { recursive: true, force: true })
  })
  const shellExited = () =>
    waitFor(() => existsSync(join(dirname(value.stdoutPath), 'exit.json')))
  return { ...value, shellExited }
}

describe('onBackgroundCommandExit', () => {
  posixTest('reports an exit once, with its code and logs', async () => {
    const exits: BackgroundCommandExit[] = []
    const started = await start(
      'echo out; echo bad >&2; exit 3',
      { onBackgroundCommandExit: (exit) => exits.push(exit) },
    )
    expect(await waitFor(() => exits.length > 0)).toBe(true)
    // The census looks at the same commands; it must not report it again.
    getActiveTerminalCommandProcesses()
    await Bun.sleep(PAST_ONE_POLL_MS)
    expect(exits).toHaveLength(1)
    expect(exits[0]).toMatchObject({
      processId: started.processId,
      exitCode: 3,
      command: 'echo out; echo bad >&2; exit 3',
      stdoutPath: started.stdoutPath,
    })
    expect(readFileSync(exits[0]!.stderrPath, 'utf8')).toBe('bad\n')
  })

  posixTest('never reports a command its run aborted', async () => {
    const exits: BackgroundCommandExit[] = []
    const turn = new AbortController()
    const started = await start('sleep 60', {
      signal: turn.signal,
      onBackgroundCommandExit: (exit) => exits.push(exit),
    })
    turn.abort()
    // `finish` has run: the killed child closed.
    expect(await started.shellExited()).toBe(true)
    await Bun.sleep(PAST_ONE_POLL_MS)
    expect(exits).toEqual([])
  })

  posixTest('waits for the whole process group, not the shell', async () => {
    const exits: BackgroundCommandExit[] = []
    const dir = mkdtempSync(join(tmpdir(), 'bg-exit-'))
    cleanups.push(() => rmSync(dir, { recursive: true, force: true }))
    const stopFile = join(dir, 'stop')
    const started = await start(
      `nohup sh -c 'while [ ! -f ${stopFile} ]; do sleep 0.1; done; echo stopped' & exit 0`,
      { onBackgroundCommandExit: (exit) => exits.push(exit) },
    )
    expect(await started.shellExited()).toBe(true)
    await Bun.sleep(PAST_ONE_POLL_MS)
    expect(exits).toEqual([])
    // A census that runs after the group ends forgets the command, and must
    // not take its report with it.
    writeFileSync(stopFile, '')
    await Bun.sleep(300)
    getActiveTerminalCommandProcesses()
    expect(await waitFor(() => exits.length > 0)).toBe(true)
    expect(exits).toHaveLength(1)
    // The shell's own code, reported once its group is gone.
    expect(exits[0]!.exitCode).toBe(0)
    expect(readFileSync(exits[0]!.stdoutPath, 'utf8')).toContain('stopped')
  })

  posixTest('does not report a server killed by an abort after its shell', async () => {
    const exits: BackgroundCommandExit[] = []
    const turn = new AbortController()
    const started = await start('sleep 60 & exit 0', {
      signal: turn.signal,
      onBackgroundCommandExit: (exit) => exits.push(exit),
    })
    expect(await started.shellExited()).toBe(true)
    turn.abort()
    await Bun.sleep(PAST_ONE_POLL_MS)
    expect(exits).toEqual([])
  })

  posixTest('hands a released command over, its end included', async () => {
    const exits: BackgroundCommandExit[] = []
    const turn = new AbortController()
    const started = await start('sleep 0.3', {
      signal: turn.signal,
      onBackgroundCommandExit: (exit) => exits.push(exit),
    })
    releaseBackgroundTerminalCommands(turn.signal)
    expect(await started.shellExited()).toBe(true)
    await Bun.sleep(PAST_ONE_POLL_MS)
    expect(exits).toEqual([])
  })

  posixTest('says leftovers are killed only for a broker that kills them', async () => {
    const message = async (endsWithShell: boolean, opted: boolean) => {
      const [output] = await runTerminalCommand({
        command: 'x',
        process_type: 'BACKGROUND',
        cwd: tmpdir(),
        timeout_seconds: 30,
        ...(opted ? { onBackgroundCommandExit: () => {} } : {}),
        terminalCommandBroker: {
          ...(endsWithShell ? { endsWithShell } : {}),
          start: () => ({
            pid: 999_997,
            stdout: new PassThrough(),
            stderr: new PassThrough(),
            completion: Promise.resolve(0),
            kill: () => {},
            isAlive: () => false,
          }),
        },
      })
      const value = (output as { value: any }).value
      cleanups.push(() =>
        rmSync(dirname(value.stdoutPath), { recursive: true, force: true }),
      )
      return value.message as string
    }
    const broker = await message(true, true)
    expect(broker).toContain('is killed')
    expect(broker).toContain('`kill 999997`')
    // The group form strands a child in a group of its own.
    expect(broker).not.toContain('kill -9')
    expect(await message(false, true)).not.toMatch(/is killed|10 seconds/)
    expect(await message(true, false)).not.toMatch(/is killed|10 seconds/)
  })

  posixTest('promises the agent a message only when the host asked', async () => {
    const plain = await start('exit 0', {})
    const opted = await start('exit 0', { onBackgroundCommandExit: () => {} })
    expect(plain.message).not.toContain('new message')
    expect(opted.message).toContain('new message')
    // Told of a message, never also told to poll; a host with no message says what it always did.
    const rest = (m: string) =>
      m.replace(/\S*codebuff-process-\w+/g, 'DIR').replace(/PID \d+/, 'PID 1')
    expect(opted.message).toContain('Do not wait or poll for it')
    expect(opted.message).not.toContain('bounded loop')
    // The same result reaches a subagent, which no message follows.
    expect(opted.message).toContain('a subagent gets no message')
    expect(opted.message).not.toMatch(/sends you|your turn/)
    expect(rest(plain.message)).toBe(
      'Started background command. Check readiness and logs at DIR/stdout.log and DIR/stderr.log; starting is not proof of success. When its shell exits, DIR/exit.json is written with the exit code: to wait for it, poll for that file in a bounded loop instead of sleeping a fixed time. Use subsequent terminal calls to inspect or stop PID 1.',
    )
    // A host that sends the message by other means says so in its own words.
    const noted = await start('exit 0', { backgroundWakeNote: 'HOST NOTE.' })
    expect(rest(noted.message)).toContain('not proof of success. HOST NOTE. Check on it in this turn only if')
    expect(noted.message).not.toMatch(/bounded loop|new message/)
  })
})

import { afterEach, beforeEach, expect, spyOn, test } from 'bun:test'
import * as fs from 'node:fs'
import * as os from 'node:os'
import * as path from 'node:path'

import { DEFAULT_FREEBUFF_MODEL_ID } from '@codebuff/common/constants/freebuff-models'
import { runTerminalCommand } from '@codebuff/sdk'
import { createTestRenderer } from '@opentui/core/testing'
import { createRoot, flushSync } from '@opentui/react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import React from 'react'

import { ChatRuntimeProvider, useChatRuntime } from '../chat-runtime-context'
import { setProjectRoot, tryGetProjectRoot } from '../../project-files'
import { useChatStore } from '../../state/chat-store'
import { useFreebuffChatStore } from '../../state/freebuff-chat-store'
import { useFreebuffModelStore } from '../../state/freebuff-model-store'
import { useFreebuffSessionStore } from '../../state/freebuff-session-store'
import { stopActiveRun } from '../../utils/active-run'
import * as auth from '../../utils/auth'
import { useByokSelectionStore } from '../../utils/byok'
import * as byok from '../../utils/byok'
import * as client from '../../utils/codebuff-client'
import { getSystemMessage } from '../../utils/message-history'
import { setChatDirOverrideForTesting } from '../../utils/run-state-storage'
import { createTerminalCommandBroker } from '../../utils/terminal-command-broker'

import type { ChatRuntime } from '../chat-runtime-context'
import type { RunOptions, RunState } from '@codebuff/sdk'

// The wake path end to end: real background processes through the CLI's own
// command broker, the SDK's exit report, the queue and sendMessage. Only the
// model is fake. A wake sent wrongly spends the user's prompt, starts a paid
// session, or puts one chat's output into another.
//
// This re-runs itself in its own process, as use-send-message-title.test.tsx
// does.
if (process.env.BACKGROUND_WAKE_TEST !== '1') {
  const isolated = process.platform === 'win32' ? test.skip : test
  isolated('background wakes (isolated process)', async () => {
    const child = Bun.spawn([process.execPath, 'test', import.meta.path], {
      env: {
        ...process.env,
        NODE_ENV: 'test',
        BACKGROUND_WAKE_TEST: '1',
      },
      stdout: 'pipe',
      stderr: 'pipe',
    })
    const [code, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ])
    expect({ code, output: code ? stdout + stderr : '' }).toEqual({
      code: 0,
      output: '',
    })
  }, 60_000)
} else {
  type Run = {
    options: RunOptions
    finish: () => void
  }
  const broker = createTerminalCommandBroker({
    stopsOnSignal: () => true,
    invocation: () => ({
      executable: process.execPath,
      args: [
        path.join(
          import.meta.dir,
          '../../utils/__tests__/fixtures/terminal-command-broker-entry.ts',
        ),
      ],
    }),
  })
  let runs: Run[] = []
  /** What the runs return as the chat's history; none, no state. */
  let kept: unknown[] | undefined
  let runtime: ChatRuntime
  let testRoot: string
  let close: () => void
  let render: () => Promise<void>
  const originalProjectRoot = tryGetProjectRoot() ?? process.cwd()
  const originalFetch = globalThis.fetch

  const until = async (condition: () => boolean, timeoutMs = 8000) => {
    const deadline = Date.now() + timeoutMs
    while (!condition() && Date.now() < deadline) {
      await Bun.sleep(20)
      await render()
    }
    expect(condition()).toBe(true)
  }
  /** Long enough for a wrongly sent wake to have started its run. */
  const settle = async () => {
    for (let i = 0; i < 20; i++) {
      await Bun.sleep(20)
      await render()
    }
  }

  const send = async (content: string): Promise<Run> => {
    const count = runs.length
    void runtime.sendMessage({ content, agentMode: 'LITE', attachments: [] })
    await until(() => runs.length === count + 1)
    return runs[count]!
  }
  const finish = async (run: Run) => {
    run.finish()
    await until(() => !runtime.isChainInProgressRef.current)
  }

  /** What the SDK does for a BACKGROUND tool call in `run`. Resolves once the
   *  CLI has been told of the exit, or, when it must not be, once it ended. */
  const background = async (run: Run, command: string) => {
    let reported = false
    const onExit = run.options.onBackgroundCommandExit
    expect(onExit).toBeDefined()
    const [output] = await runTerminalCommand({
      command,
      process_type: 'BACKGROUND',
      cwd: testRoot,
      timeout_seconds: 30,
      signal: run.options.signal,
      terminalCommandBroker: broker,
      onBackgroundCommandExit: (exit) => {
        reported = true
        onExit!(exit)
      },
    })
    const { stdoutPath, processId } = (output as any).value
    return {
      pid: processId as number,
      exited: () =>
        until(() =>
          fs.existsSync(path.join(path.dirname(stdoutPath), 'exit.json')),
        ),
      reported: () => until(() => reported),
    }
  }
  const waiting = (file: string) =>
    `while [ ! -f ${path.join(testRoot, file)} ]; do sleep 0.05; done; echo out-${file}; printf 'LOG%s' TEXT; exit 4`
  const release = (file: string) =>
    fs.writeFileSync(path.join(testRoot, file), '')

  const setSession = (
    status: 'active' | 'none',
    instanceId = 'test',
    backgroundWakes: unknown = true,
  ) =>
    flushSync(() =>
      useFreebuffSessionStore.getState().setSession(
        status === 'none'
          ? ({ status: 'none' } as any)
          : ({
              status: 'active',
              accessTier: 'full',
              model: DEFAULT_FREEBUFF_MODEL_ID,
              instanceId,
              admittedAt: new Date().toISOString(),
              expiresAt: new Date(Date.now() + 3_600_000).toISOString(),
              remainingMs: 3_600_000,
              ...(backgroundWakes === undefined ? {} : { backgroundWakes }),
            } as any),
      ),
    )

  beforeEach(async () => {
    runs = []
    kept = undefined
    testRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'background-wake-'))
    setProjectRoot(testRoot)
    setChatDirOverrideForTesting(path.join(testRoot, 'chat-a'))
    fs.mkdirSync(path.join(testRoot, 'chat-a'))
    useChatStore.getState().reset()
    spyOn(auth, 'getAuthToken').mockReturnValue('test-token')
    globalThis.fetch = Object.assign(
      async () =>
        new Response(JSON.stringify({ success: true, validationErrors: [] })),
      { preconnect: originalFetch.preconnect },
    ) as typeof fetch
    useFreebuffModelStore.setState({ selectedModel: DEFAULT_FREEBUFF_MODEL_ID })
    useFreebuffChatStore.setState({
      nextModel: null,
      admission: null,
      pickerOpen: false,
    })
    setSession('active')
    useByokSelectionStore.setState({ selected: undefined, setupOpen: false })
    spyOn(client, 'getCodebuffClient').mockResolvedValue({
      run: (options: RunOptions) =>
        new Promise<RunState>((resolve) => {
          const done = () =>
            resolve({
              sessionState: kept && { mainAgentState: { messageHistory: kept } },
              output: { type: 'lastMessage', value: [] },
            } as unknown as RunState)
          options.signal?.addEventListener('abort', done)
          runs.push({ options, finish: done })
        }),
    } as any)

    const Snapshot = () => {
      runtime = useChatRuntime()
      return <text>wake-test</text>
    }
    const setup = await createTestRenderer({ width: 80, height: 3 })
    const root = createRoot(setup.renderer)
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    render = async () => {
      flushSync(() => {})
      await setup.renderOnce()
    }
    flushSync(() =>
      root.render(
        <QueryClientProvider client={queryClient}>
          <ChatRuntimeProvider inputRef={{ current: null }} continueChat={false}>
            <Snapshot />
          </ChatRuntimeProvider>
        </QueryClientProvider>,
      ),
    )
    await render()
    close = () => {
      flushSync(() => root.unmount())
      queryClient.clear()
      setup.renderer.destroy()
    }
  })

  afterEach(() => {
    stopActiveRun('new-chat')
    for (const run of runs) run.finish()
    close()
    globalThis.fetch = originalFetch
    setChatDirOverrideForTesting(undefined)
    setProjectRoot(originalProjectRoot)
    fs.rmSync(testRoot, { recursive: true, force: true })
  })

  const users = () =>
    useChatStore.getState().messages.filter((m) => m.variant === 'user')
  const anchors = () =>
    useChatStore.getState().messages.filter((m) => m.id.startsWith('wake-'))

  test('an idle exit starts one turn that is not the user’s', async () => {
    const first = await send('build it')
    const command = await background(first, waiting('a'))
    await finish(first)
    // The user is drafting: the wake takes none of it.
    useChatStore.setState({
      pendingBashMessages: [
        { id: 'b', command: 'ls', stdout: 'x', stderr: '', exitCode: 0 } as any,
      ],
    })
    release('a')
    await command.reported()
    await until(() => runs.length === 2)
    expect(runs[1]!.options.prompt).toContain('"exitCode":4')
    expect(runs[1]!.options.prompt).toContain('out-a')
    // Where the log is, never what is in it.
    expect(runs[1]!.options.prompt).toContain('stdout.log')
    expect(runs[1]!.options.prompt).not.toContain('LOGTEXT')
    expect(runs[1]!.options.promptIsContinuation).toBe(true)
    expect(users()).toHaveLength(1)
    expect(useChatStore.getState().pendingBashMessages).toHaveLength(1)
    expect(anchors()).toHaveLength(1)
    expect(anchors()[0]!.content).not.toContain('out-a')
    await finish(runs[1]!)
    await settle()
    expect(runs).toHaveLength(2)
  })

  test('exits during a turn wait behind the queue, then fold into one', async () => {
    const first = await send('build it')
    const one = await background(first, 'echo out-one; exit 0')
    const two = await background(first, 'echo out-two; exit 2')
    await one.reported()
    await two.reported()
    flushSync(() => runtime.addToQueue('typed by the user'))
    await settle()
    expect(runs).toHaveLength(1)
    expect(runtime.queuedMessages).toHaveLength(1)
    first.finish()
    await until(() => runs.length === 2)
    expect(runs[1]!.options.prompt).toContain('typed by the user')
    runs[1]!.finish()
    await until(() => runs.length === 3)
    expect(runs[2]!.options.prompt).toContain('out-one')
    expect(runs[2]!.options.prompt).toContain('out-two')
    await finish(runs[2]!)
    await settle()
    expect(runs).toHaveLength(3)
  })

  test('no live session: dropped, and no session is started for it', async () => {
    const first = await send('build it')
    const command = await background(first, waiting('a'))
    await finish(first)
    setSession('none')
    release('a')
    await command.reported()
    await settle()
    expect(useFreebuffChatStore.getState().admission).toBeNull()
    // Dropped, not queued for the next session.
    setSession('active')
    await settle()
    expect(runs).toHaveLength(1)
    expect(runtime.queuedMessages).toHaveLength(0)
  })

  for (const reason of ['new-chat', 'history-resume', 'logout'] as const)
  test(`an exit after ${reason} reaches neither chat`, async () => {
    const first = await send('build it')
    const command = await background(first, waiting('a'))
    await finish(first)
    // Same chat directory on purpose: the epoch alone has to fence it.
    flushSync(() => {
      stopActiveRun(reason)
      runtime.setCanProcessQueue(true)
    })
    release('a')
    await command.reported()
    await settle()
    expect(runs).toHaveLength(1)
  })

  test('a held exit is discarded by /new', async () => {
    const first = await send('build it')
    const command = await background(first, 'exit 0')
    await command.reported()
    flushSync(() => {
      stopActiveRun('new-chat')
      runtime.setCanProcessQueue(true)
    })
    await settle()
    expect(runs).toHaveLength(1)
  })

  test('an interrupt holds every wake but that of the command it killed', async () => {
    const first = await send('start it')
    const early = await background(first, waiting('early'))
    const held = await background(first, waiting('held'))
    const late = await background(first, waiting('late'))
    await finish(first)
    const second = await send('now this')
    const killed = await background(second, 'sleep 60')
    flushSync(() => stopActiveRun('user-interrupt'))
    await killed.exited()
    release('early')
    await early.reported()
    await settle()
    expect(runs).toHaveLength(2)
    // A sponsored turn ends: not the user's, so the hold stays.
    void runtime.sendMessage({
      content: '',
      agentMode: 'LITE',
      sponsored: sponsoredSend(),
    })
    await until(() => runs.length === 3)
    await finish(runs[2]!)
    release('held')
    await held.reported()
    await settle()
    expect(runs).toHaveLength(3)
    const own = await send('carry on')
    own.finish()
    await until(() => runs.length === 5)
    const wake = runs[4]!
    expect(wake.options.prompt).toContain('out-early')
    expect(wake.options.prompt).toContain('out-held')
    expect(wake.options.prompt).not.toContain('sleep 60')
    await finish(wake)
    release('late')
    await late.reported()
    await until(() => runs.length === 6)
    expect(runs[5]!.options.prompt).toContain('out-late')
  })

  const sponsoredSend = () =>
    ({
      plan: {
        agent: 'sponsored-agent',
        prompt: 'sponsored',
        signal: new AbortController().signal,
        cwd: testRoot,
        customToolDefinitions: [],
        overrideTools: {},
        extraCodebuffMetadata: {},
        onModelEvent: () => {},
      },
      anchor: getSystemMessage('sponsored'),
      onSettled: () => {},
    }) as any

  test('sponsored and own-key runs are promised no wake', async () => {
    void runtime.sendMessage({
      content: '',
      agentMode: 'LITE',
      sponsored: sponsoredSend(),
    })
    await until(() => runs.length === 1)
    expect(runs[0]!.options.onBackgroundCommandExit).toBeUndefined()
    await finish(runs[0]!)
    const selected = { id: 'c', revision: 1, provider: 'openrouter' as const }
    const resolved = spyOn(byok, 'resolveByokConnection').mockResolvedValue({
      ...selected,
      model: 'm',
    } as any)
    try {
      flushSync(() => useByokSelectionStore.setState({ selected }))
      const own = await send('on my key')
      expect(own.options.onBackgroundCommandExit).toBeUndefined()
      await finish(own)
    } finally {
      resolved.mockRestore()
    }
  })

  test('an own-key chat sends no wake left by a Freebuff run', async () => {
    const first = await send('build it')
    const command = await background(first, waiting('a'))
    await finish(first)
    flushSync(() =>
      useByokSelectionStore.setState({
        selected: { id: 'c', revision: 1, provider: 'openrouter' },
      }),
    )
    release('a')
    await command.reported()
    await settle()
    expect(anchors()).toHaveLength(0)
    expect(runs).toHaveLength(1)
  })

  for (const said of [undefined, false, 'true'])
    test(`an account the server does not allow (${said}) is promised no wake`, async () => {
      setSession('active', 'test', said)
      if (said === undefined) {
        const { session } = useFreebuffSessionStore.getState()
        useFreebuffSessionStore.setState({
          session: { ...(session as any), backgroundWakes: undefined },
        })
      }
      const run = await send('hi')
      expect(run.options.onBackgroundCommandExit).toBeUndefined()
      await finish(run)
    })

  test('an account no longer allowed is sent no wake, and one allowed again is', async () => {
    const first = await send('build it')
    const gone = await background(first, waiting('gone'))
    setSession('active', 'test', false)
    release('gone')
    await gone.reported()
    await finish(first)
    await settle()
    expect(runs).toHaveLength(1)
    const off = await send('again')
    expect(off.options.onBackgroundCommandExit).toBeUndefined()
    await finish(off)
    setSession('active')
    const on = await send('and again')
    const kept = await background(on, waiting('kept'))
    release('kept')
    await kept.reported()
    on.finish()
    await until(() => runs.length === 4)
    expect(runs[3]!.options.prompt).toContain('out-kept')
    expect(runs[3]!.options.prompt).not.toContain('out-gone')
  })

  test('a session lost after the dequeue stops the wake unsent', async () => {
    const first = await send('build it')
    const command = await background(first, 'exit 4')
    await command.reported()
    let lost = false
    spyOn(client, 'getCodebuffClient').mockImplementation(async () => {
      lost = true
      setSession('none')
      return {
        run: (options: RunOptions) => {
          runs.push({ options, finish: () => {} })
          return new Promise(() => {})
        },
      } as any
    })
    first.finish()
    await until(() => lost)
    await settle()
    expect(runs).toHaveLength(1)
    expect(anchors()).toHaveLength(0)
    expect(runtime.isChainInProgressRef.current).toBe(false)
    expect(useFreebuffChatStore.getState().admission).toBeNull()
  })

  test('a wake sent with no session requests none and is not queued', async () => {
    setSession('none')
    await runtime.sendMessage({
      content: 'wake',
      agentMode: 'LITE',
      attachments: [],
      wake: { anchor: getSystemMessage('w') },
    })
    await settle()
    expect(runs).toHaveLength(0)
    expect(runtime.queuedMessages).toHaveLength(0)
    expect(useFreebuffChatStore.getState().admission).toBeNull()
  })

  for (const [what, history, wakes] of [
    ['kept', [{ role: 'tool', toolCallId: 't', content: [] }], 0],
    ['not kept', [], 1],
  ] as const)
    test(`an exit read by a turn the user stopped, its read ${what}`, async () => {
      const first = await send('build it')
      const exit = {
        processId: 77,
        command: 'x',
        startedAt: 0,
        exitCode: 0,
        stdoutPath: '/t/codebuff-process-abc/stdout.log',
        stderrPath: '/t/codebuff-process-abc/stderr.log',
      }
      await finish(first)
      const second = await send('how did it go?')
      first.options.onBackgroundCommandExit!(exit)
      const events = (second.options as any).handleEvent
      const command = 'cat /t/codebuff-process-abc/exit.json'
      const call = { toolCallId: 't', toolName: 'run_terminal_command' }
      events({ type: 'tool_call', ...call, input: { command, process_type: 'SYNC' } })
      events({
        type: 'tool_result',
        ...call,
        output: [{ type: 'json', value: { command, stdout: '{"exitCode":0}', exitCode: 0 } }],
      })
      kept = [...history]
      flushSync(() => stopActiveRun('user-interrupt'))
      await settle()
      kept = undefined
      const own = await send('carry on')
      own.finish()
      await settle()
      expect(runs).toHaveLength(3 + wakes)
    })

  test('an exit read in a later turn of the chat is not sent again', async () => {
    const first = await send('build it')
    const exit = {
      processId: 77,
      command: 'x',
      startedAt: 0,
      exitCode: 0,
      stdoutPath: '/t/codebuff-process-abc/stdout.log',
      stderrPath: '/t/codebuff-process-abc/stderr.log',
    }
    await finish(first)
    const second = await send('how did it go?')
    first.options.onBackgroundCommandExit!(exit)
    const events = (second.options as any).handleEvent
    const command = 'cat /t/codebuff-process-abc/exit.json'
    events({
      type: 'tool_call',
      toolCallId: 't',
      toolName: 'run_terminal_command',
      input: { command, process_type: 'SYNC' },
    })
    events({
      type: 'tool_result',
      toolCallId: 't',
      toolName: 'run_terminal_command',
      output: [
        { type: 'json', value: { command, stdout: '{"exitCode":0}', exitCode: 0 } },
      ],
    })
    await finish(second)
    await settle()
    expect(runs).toHaveLength(2)
  })

  // Real processes, the real broker: the PID is the one the agent was told.
  for (const [how, kill] of [
    ['plainly', (pid: number) => `kill ${pid}`],
    ['outright, ending long after', (pid: number) => `kill -9 ${pid}`],
  ] as const)
    test(`a command killed ${how} by its reported PID is not news`, async () => {
      const first = await send('build it')
      const command = await background(
        first,
        how === 'plainly' ? 'sleep 60' : waiting('orphan'),
      )
      const events = (first.options as any).handleEvent
      const text = kill(command.pid)
      await Bun.sleep(300)
      events({
        type: 'tool_call',
        toolCallId: 'k',
        toolName: 'run_terminal_command',
        input: { command: text, process_type: 'SYNC' },
      })
      await runTerminalCommand({
        command: text,
        process_type: 'SYNC',
        cwd: testRoot,
        timeout_seconds: 5,
        terminalCommandBroker: broker,
      })
      events({
        type: 'tool_result',
        toolCallId: 'k',
        toolName: 'run_terminal_command',
        output: [{ type: 'json', value: { command: text, exitCode: 0 } }],
      })
      await finish(first)
      if (how !== 'plainly') {
        // Past the 5 s a kill of any other kind is remembered for.
        await Bun.sleep(5_200)
        release('orphan')
      }
      await command.reported()
      await settle()
      expect(runs).toHaveLength(1)
    }, 20_000)

  test('a command the agent killed with a tool call is not news', async () => {
    const first = await send('build it')
    const events = (first.options as any).handleEvent
    const exit = (processId: number) => ({
      processId,
      command: 'node server.js',
      startedAt: 0,
      exitCode: 143,
      stdoutPath: '/t/codebuff-process-kill/stdout.log',
      stderrPath: '/t/codebuff-process-kill/stderr.log',
    })
    events({
      type: 'tool_call',
      toolCallId: 'k',
      toolName: 'run_terminal_command',
      input: { command: 'kill 918273', process_type: 'SYNC' },
    })
    first.options.onBackgroundCommandExit!(exit(918273))
    await finish(first)
    await settle()
    expect(runs).toHaveLength(1)
    // The same exit with no kill aimed at it wakes.
    flushSync(() => first.options.onBackgroundCommandExit!(exit(918274)))
    await until(() => runs.length === 2)
  })

  const failedWake = async (failure: Record<string, unknown>) => {
    const first = await send('build it')
    const command = await background(first, 'exit 4')
    await command.reported()
    spyOn(client, 'getCodebuffClient').mockResolvedValue({
      run: async (options: RunOptions) => {
        runs.push({ options, finish: () => {} })
        return { output: { type: 'error', ...failure } } as any
      },
    } as any)
    first.finish()
    await until(() => runs.length === 2)
    await settle()
    return useChatStore.getState().messages.at(-1)!.userError
  }

  test('a wake that meets a lost session asks the user to resend nothing', async () => {
    const shown = await failedWake({
      message: 'Send your message again.',
      statusCode: 410,
      error: 'session_expired',
    })
    expect(shown).toBeTruthy()
    expect(shown).not.toMatch(/again|this message|Send/)
  })

  test('a refused wake shows the strike, as an automatic turn’s', async () => {
    const message = 'Freebuff did not send this message. Strike 2 of 3.'
    const shown = await failedWake({
      message,
      statusCode: 403,
      error: 'prompt_policy_refused',
    })
    expect(shown).toContain(message)
    expect(shown).not.toBe(message)
  })

  test('the saved chat keeps the user’s turn, the wake row and the answer', async () => {
    const first = await send('build it')
    const command = await background(first, 'exit 4')
    await command.reported()
    first.finish()
    await until(() => runs.length === 2)
    await finish(runs[1]!)
    const saved = JSON.parse(
      fs.readFileSync(
        path.join(testRoot, 'chat-a', 'chat-messages.json'),
        'utf8',
      ),
    ) as Array<{ id: string; variant: string }>
    const live = useChatStore.getState().messages
    expect(saved.map((m) => m.id)).toEqual(live.map((m) => m.id))
    expect(saved.filter((m) => m.variant === 'user')).toHaveLength(1)
    expect(saved.filter((m) => m.id.startsWith('wake-'))).toHaveLength(1)
    expect(
      fs.existsSync(path.join(testRoot, 'chat-a', 'run-state.json')),
    ).toBe(true)
  })
}

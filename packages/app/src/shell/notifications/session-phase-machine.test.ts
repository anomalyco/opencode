import { describe, expect, test } from "bun:test"
import {
  INITIAL_SESSION_PHASE_STATE,
  transitionSessionPhase,
  type SessionPhase,
  type SessionPhaseState,
} from "./session-phase-machine"

describe("session announcement phases", () => {
  test("does not announce responding until a model step starts", () => {
    const started = transitionSessionPhase(INITIAL_SESSION_PHASE_STATE, {
      type: "execution.started",
      sessionID: "session",
      eventID: "start",
    })

    expect(started.phase).toBeUndefined()
    expect(started.state.session?.phase).toBeUndefined()
  })

  test("recognizes delivered user input before the first model step, but not a control item", () => {
    const queued = transitionSessionPhase(INITIAL_SESSION_PHASE_STATE, {
      type: "input.enqueued",
      sessionID: "response",
      inputID: "prompt",
      response: true,
    })

    const started = transitionSessionPhase(queued.state, {
      type: "execution.started",
      sessionID: "response",
      eventID: "response-start",
    })

    const delivered = transitionSessionPhase(started.state, {
      type: "input.delivered",
      sessionID: "response",
      inputID: "prompt",
    })

    const failed = transitionSessionPhase(delivered.state, {
      type: "execution.ended",
      sessionID: "response",
      eventID: "response-failed",
    })

    const resolved = transitionSessionPhase(failed.state, {
      type: "execution.outcome.resolved",
      sessionID: "response",
      eventID: "response-failed",
    })

    const compacting = transitionSessionPhase(INITIAL_SESSION_PHASE_STATE, {
      type: "execution.started",
      sessionID: "compact",
      eventID: "compact-start",
    })

    const compacted = transitionSessionPhase(compacting.state, {
      type: "execution.ended",
      sessionID: "compact",
      eventID: "compact-end",
    })

    const compactResult = transitionSessionPhase(compacted.state, {
      type: "execution.outcome.resolved",
      sessionID: "compact",
      eventID: "compact-end",
    })

    expect(resolved.responseStarted).toBe(true)
    expect(compactResult.responseStarted).toBe(false)
  })

  test("reports each phase once until a different phase begins", () => {
    const started = transitionSessionPhase(INITIAL_SESSION_PHASE_STATE, {
      type: "execution.started",
      sessionID: "session",
      eventID: "start",
    })

    const reasoning = transitionSessionPhase(started.state, { type: "reasoning.started", sessionID: "session" })
    const repeated = transitionSessionPhase(reasoning.state, { type: "reasoning.started", sessionID: "session" })

    const tool = transitionSessionPhase(repeated.state, {
      type: "tool.called",
      sessionID: "session",
    })

    const response = transitionSessionPhase(tool.state, { type: "step.started", sessionID: "session" })

    expect([started.phase, reasoning.phase, repeated.phase, tool.phase, response.phase]).toEqual([
      undefined,
      "thinking",
      undefined,
      "tool",
      undefined,
    ])
  })

  test("does not repeat the tool status on each pass through a tool loop, but still counts the response", () => {
    const events = [
      { type: "execution.started", sessionID: "session", eventID: "start" },
      { type: "tool.called", sessionID: "session" },
      { type: "step.started", sessionID: "session" },
      { type: "tool.called", sessionID: "session" },
      { type: "text.started", sessionID: "session" },
    ] as const

    const phases = events.reduce<{ state: SessionPhaseState; phases: (SessionPhase | undefined)[] }>(
      (current, event) => {
        const next = transitionSessionPhase(current.state, event)

        return { state: next.state, phases: [...current.phases, next.phase] }
      },
      { state: INITIAL_SESSION_PHASE_STATE, phases: [] },
    )

    const ended = transitionSessionPhase(phases.state, {
      type: "execution.ended",
      sessionID: "session",
      eventID: "end",
    })

    const resolved = transitionSessionPhase(ended.state, {
      type: "execution.outcome.resolved",
      sessionID: "session",
      eventID: "end",
    })

    expect(phases.phases).toEqual([undefined, "tool", undefined, undefined, undefined])
    expect(resolved.responseStarted).toBe(true)
  })

  test("tracks sessions independently and clears state on completion", () => {
    const one = transitionSessionPhase(INITIAL_SESSION_PHASE_STATE, {
      type: "execution.started",
      sessionID: "one",
      eventID: "one-start",
    })

    const two = transitionSessionPhase(one.state, { type: "shell.started", sessionID: "two", shellID: "shell-two" })

    const ended = transitionSessionPhase(two.state, {
      type: "execution.ended",
      sessionID: "one",
      eventID: "one-end",
    })

    expect(two.state.one?.phase).toBeUndefined()
    expect(two.state.two?.phase).toBe("shell")
    expect(ended.state.one).toEqual({
      execution: { status: "ended", eventID: "one-end", responseStarted: false, observed: true },
    })
    expect(ended.state.two?.phase).toBe("shell")
  })

  test("ends only the matching standalone shell command", () => {
    const started = transitionSessionPhase(INITIAL_SESSION_PHASE_STATE, {
      type: "shell.started",
      sessionID: "session",
      shellID: "shell-1",
    })

    const stale = transitionSessionPhase(started.state, {
      type: "shell.ended",
      sessionID: "session",
      shellID: "shell-0",
    })

    const ended = transitionSessionPhase(stale.state, {
      type: "shell.ended",
      sessionID: "session",
      shellID: "shell-1",
    })

    expect(stale.state).toBe(started.state)
    expect(ended.accepted).toBe(true)
    expect(ended.state).toEqual({})
  })

  test("returns to responding when a shell tool finishes", () => {
    const started = transitionSessionPhase(INITIAL_SESSION_PHASE_STATE, {
      type: "execution.started",
      sessionID: "session",
      eventID: "execution",
    })

    const tool = transitionSessionPhase(started.state, {
      type: "tool.called",
      sessionID: "session",
    })

    const shell = transitionSessionPhase(tool.state, {
      type: "shell.started",
      sessionID: "session",
      shellID: "shell-1",
    })

    const ended = transitionSessionPhase(shell.state, {
      type: "shell.ended",
      sessionID: "session",
      shellID: "shell-1",
    })

    expect(ended.phase).toBe("responding")
    expect(ended.state.session?.phase).toBe("responding")
  })

  test("rejects a delayed outcome after a newer execution starts", () => {
    const started = transitionSessionPhase(INITIAL_SESSION_PHASE_STATE, {
      type: "execution.started",
      sessionID: "session",
      eventID: "first-start",
    })

    const step = transitionSessionPhase(started.state, { type: "step.started", sessionID: "session" })

    const ended = transitionSessionPhase(step.state, {
      type: "execution.ended",
      sessionID: "session",
      eventID: "first-end",
    })

    const restarted = transitionSessionPhase(ended.state, {
      type: "execution.started",
      sessionID: "session",
      eventID: "second-start",
    })

    const secondStep = transitionSessionPhase(restarted.state, { type: "step.started", sessionID: "session" })

    const stale = transitionSessionPhase(secondStep.state, {
      type: "execution.outcome.resolved",
      sessionID: "session",
      eventID: "first-end",
    })

    const current = transitionSessionPhase(secondStep.state, {
      type: "execution.ended",
      sessionID: "session",
      eventID: "second-end",
    })

    const resolved = transitionSessionPhase(current.state, {
      type: "execution.outcome.resolved",
      sessionID: "session",
      eventID: "second-end",
    })

    expect(stale.accepted).toBe(false)
    expect(stale.state).toBe(secondStep.state)
    expect(resolved.accepted).toBe(true)
    expect(resolved.state).toEqual({})
  })
  test("reports a failure after a start it saw even when no model step began", () => {
    const started = transitionSessionPhase(INITIAL_SESSION_PHASE_STATE, {
      type: "execution.started",
      sessionID: "session",
      eventID: "start",
    })

    const ended = transitionSessionPhase(started.state, {
      type: "execution.ended",
      sessionID: "session",
      eventID: "end",
    })

    const resolved = transitionSessionPhase(ended.state, {
      type: "execution.outcome.resolved",
      sessionID: "session",
      eventID: "end",
    })

    expect(resolved.responseStarted).toBe(false)
    expect(resolved.observed).toBe(true)
  })

  test("does not report an outcome for a run it joined after the start", () => {
    const ended = transitionSessionPhase(INITIAL_SESSION_PHASE_STATE, {
      type: "execution.ended",
      sessionID: "session",
      eventID: "end",
    })

    const resolved = transitionSessionPhase(ended.state, {
      type: "execution.outcome.resolved",
      sessionID: "session",
      eventID: "end",
    })

    expect(resolved.observed).toBe(false)
  })
  test("still recognises a standalone shell's end after a run starts and ends around it", () => {
    const shell = transitionSessionPhase(INITIAL_SESSION_PHASE_STATE, {
      type: "shell.started",
      sessionID: "session",
      shellID: "shell-1",
    })

    const started = transitionSessionPhase(shell.state, {
      type: "execution.started",
      sessionID: "session",
      eventID: "start",
    })

    const ended = transitionSessionPhase(started.state, {
      type: "execution.ended",
      sessionID: "session",
      eventID: "end",
    })

    const resolved = transitionSessionPhase(ended.state, {
      type: "execution.outcome.resolved",
      sessionID: "session",
      eventID: "end",
    })

    const shellEnded = transitionSessionPhase(resolved.state, {
      type: "shell.ended",
      sessionID: "session",
      shellID: "shell-1",
    })

    expect(shellEnded.accepted).toBe(true)
    expect(shellEnded.state).toEqual({})
  })
  test("still recognises a standalone shell's end after the queued input around it is delivered", () => {
    const events = [
      { type: "shell.started", sessionID: "session", shellID: "shell-1" },
      { type: "input.enqueued", sessionID: "session", inputID: "input-1", response: true },
      { type: "execution.started", sessionID: "session", eventID: "start" },
      { type: "execution.ended", sessionID: "session", eventID: "end" },
      { type: "execution.outcome.resolved", sessionID: "session", eventID: "end" },
      { type: "input.delivered", sessionID: "session", inputID: "input-1" },
    ] as const

    const state = events.reduce(
      (current, event) => transitionSessionPhase(current, event).state,
      INITIAL_SESSION_PHASE_STATE,
    )

    expect(
      transitionSessionPhase(state, { type: "shell.ended", sessionID: "session", shellID: "shell-1" }).accepted,
    ).toBe(true)
  })
  test("reports the end of a run it joined once model activity showed it was responding", () => {
    const step = transitionSessionPhase(INITIAL_SESSION_PHASE_STATE, { type: "step.started", sessionID: "session" })
    const ended = transitionSessionPhase(step.state, { type: "execution.ended", sessionID: "session", eventID: "end" })

    const resolved = transitionSessionPhase(ended.state, {
      type: "execution.outcome.resolved",
      sessionID: "session",
      eventID: "end",
    })

    expect(step.phase).toBe("responding")
    expect(resolved.accepted).toBe(true)
    expect(resolved.responseStarted).toBe(true)
  })
  test("forgets a cancelled queued input, so its delivery no longer marks a response", () => {
    const events = [
      { type: "input.enqueued", sessionID: "session", inputID: "input-1", response: true },
      { type: "execution.started", sessionID: "session", eventID: "start" },
      { type: "input.cancelled", sessionID: "session", inputID: "input-1" },
      { type: "input.delivered", sessionID: "session", inputID: "input-1" },
      { type: "execution.ended", sessionID: "session", eventID: "end" },
    ] as const

    const state = events.reduce(
      (current, event) => transitionSessionPhase(current, event).state,
      INITIAL_SESSION_PHASE_STATE,
    )

    const resolved = transitionSessionPhase(state, {
      type: "execution.outcome.resolved",
      sessionID: "session",
      eventID: "end",
    })

    expect(resolved.responseStarted).toBe(false)
  })

  test("drops everything it tracked for a deleted session", () => {
    const step = transitionSessionPhase(INITIAL_SESSION_PHASE_STATE, { type: "step.started", sessionID: "session" })
    const deleted = transitionSessionPhase(step.state, { type: "session.deleted", sessionID: "session" })

    expect(deleted.state).toEqual({})
    expect(transitionSessionPhase(deleted.state, { type: "session.deleted", sessionID: "session" }).state).toBe(
      deleted.state,
    )
  })
  test("does not start tracking a run when a queued input is delivered before any run is known", () => {
    const events = [
      { type: "input.enqueued", sessionID: "session", inputID: "input-1", response: true },
      { type: "input.delivered", sessionID: "session", inputID: "input-1" },
      { type: "execution.ended", sessionID: "session", eventID: "end" },
    ] as const

    const state = events.reduce(
      (current, event) => transitionSessionPhase(current, event).state,
      INITIAL_SESSION_PHASE_STATE,
    )

    const resolved = transitionSessionPhase(state, {
      type: "execution.outcome.resolved",
      sessionID: "session",
      eventID: "end",
    })

    expect(resolved.observed).toBe(false)
  })
  test("does not announce responding again when a subagent's report wakes a run that is still the same stretch of work", () => {
    const events = [
      { type: "execution.started", sessionID: "session", eventID: "first" },
      { type: "tool.called", sessionID: "session" },
      { type: "execution.ended", sessionID: "session", eventID: "first-end" },
      { type: "execution.outcome.resolved", sessionID: "session", eventID: "first-end", resumes: true },
      { type: "execution.started", sessionID: "session", eventID: "second" },
      { type: "step.started", sessionID: "session" },
      { type: "reasoning.started", sessionID: "session" },
    ] as const

    const phases = events.reduce<{ state: SessionPhaseState; phases: (SessionPhase | undefined)[] }>(
      (current, event) => {
        const next = transitionSessionPhase(current.state, event)

        return { state: next.state, phases: [...current.phases, next.phase] }
      },
      { state: INITIAL_SESSION_PHASE_STATE, phases: [] },
    )

    expect(phases.phases).toEqual([undefined, "tool", undefined, undefined, undefined, undefined, "thinking"])
  })

  test("announces responding for a new run once the previous one was resolved as finished", () => {
    const events = [
      { type: "execution.started", sessionID: "session", eventID: "first" },
      { type: "tool.called", sessionID: "session" },
      { type: "execution.ended", sessionID: "session", eventID: "first-end" },
      { type: "execution.outcome.resolved", sessionID: "session", eventID: "first-end" },
      { type: "execution.started", sessionID: "session", eventID: "second" },
    ] as const

    const state = events.reduce(
      (current, event) => transitionSessionPhase(current, event).state,
      INITIAL_SESSION_PHASE_STATE,
    )

    expect(transitionSessionPhase(state, { type: "step.started", sessionID: "session" }).phase).toBe("responding")
  })
  test("still counts a resumed run as a response when it ends in the phase it kept", () => {
    const events = [
      { type: "execution.started", sessionID: "session", eventID: "first" },
      { type: "step.started", sessionID: "session" },
      { type: "execution.ended", sessionID: "session", eventID: "first-end" },
      { type: "execution.outcome.resolved", sessionID: "session", eventID: "first-end", resumes: true },
      { type: "execution.started", sessionID: "session", eventID: "second" },
      { type: "step.started", sessionID: "session" },
      { type: "execution.ended", sessionID: "session", eventID: "second-end" },
    ] as const

    const state = events.reduce(
      (current, event) => transitionSessionPhase(current, event).state,
      INITIAL_SESSION_PHASE_STATE,
    )

    const resolved = transitionSessionPhase(state, {
      type: "execution.outcome.resolved",
      sessionID: "session",
      eventID: "second-end",
    })

    expect(resolved.responseStarted).toBe(true)
  })

  test("a new prompt from the user starts fresh, so a phase kept for a wake that never came does not silence it", () => {
    const events = [
      { type: "execution.started", sessionID: "session", eventID: "first" },
      { type: "tool.called", sessionID: "session" },
      { type: "execution.ended", sessionID: "session", eventID: "first-end" },
      { type: "execution.outcome.resolved", sessionID: "session", eventID: "first-end", resumes: true },
      { type: "input.enqueued", sessionID: "session", inputID: "prompt", response: true, user: true },
      { type: "execution.started", sessionID: "session", eventID: "second" },
    ] as const

    const state = events.reduce(
      (current, event) => transitionSessionPhase(current, event).state,
      INITIAL_SESSION_PHASE_STATE,
    )

    expect(transitionSessionPhase(state, { type: "step.started", sessionID: "session" }).phase).toBe("responding")
  })

  test("a synthetic wake, such as a subagent's report, keeps the phase", () => {
    const events = [
      { type: "execution.started", sessionID: "session", eventID: "first" },
      { type: "tool.called", sessionID: "session" },
      { type: "execution.ended", sessionID: "session", eventID: "first-end" },
      { type: "execution.outcome.resolved", sessionID: "session", eventID: "first-end", resumes: true },
      { type: "input.enqueued", sessionID: "session", inputID: "report", response: true },
      { type: "execution.started", sessionID: "session", eventID: "second" },
    ] as const

    const state = events.reduce(
      (current, event) => transitionSessionPhase(current, event).state,
      INITIAL_SESSION_PHASE_STATE,
    )

    expect(transitionSessionPhase(state, { type: "step.started", sessionID: "session" }).phase).toBeUndefined()
  })
})

export type SessionPhase = "responding" | "thinking" | "tool" | "shell"

type SessionExecution =
  | { readonly status: "running"; readonly id: string; readonly responseStarted: boolean }
  // A run this client joined midway: no start event, known to be a response from its first model activity.
  | { readonly status: "joined" }
  | {
      readonly status: "ended"
      readonly eventID: string
      readonly responseStarted: boolean
      // Whether this client saw the execution start, so a failure it ends in can be reported.
      readonly observed: boolean
    }

type SessionState = {
  readonly phase?: SessionPhase
  readonly execution?: SessionExecution
  readonly shellID?: string
  readonly pendingInputs?: readonly string[]
}

export type SessionPhaseState = Readonly<Record<string, SessionState>>

// What each model-activity event says the model is doing.
const MODEL_PHASES = {
  "reasoning.started": "thinking",
  "tool.called": "tool",
  "step.started": "responding",
  "text.started": "responding",
} as const satisfies Record<string, SessionPhase>

export type SessionPhaseEvent =
  | { readonly type: "execution.started"; readonly sessionID: string; readonly eventID: string }
  | {
      readonly type: "input.enqueued"
      readonly sessionID: string
      readonly inputID: string
      readonly response: boolean
      // From the person at the keyboard, rather than synthesised, such as by a subagent's report.
      readonly user?: boolean
    }
  | { readonly type: "input.delivered" | "input.cancelled"; readonly sessionID: string; readonly inputID: string }
  | { readonly type: "step.started" | "text.started"; readonly sessionID: string }
  | { readonly type: "reasoning.started"; readonly sessionID: string }
  | { readonly type: "tool.called"; readonly sessionID: string }
  | { readonly type: "shell.started"; readonly sessionID: string; readonly shellID: string }
  | { readonly type: "shell.ended"; readonly sessionID: string; readonly shellID: string }
  | { readonly type: "execution.ended"; readonly sessionID: string; readonly eventID: string }
  | {
      readonly type: "execution.outcome.resolved"
      readonly sessionID: string
      readonly eventID: string
      // The run ended only to be woken again, such as by a subagent's report, so the work it was doing carries on.
      readonly resumes?: boolean
    }
  | { readonly type: "session.deleted"; readonly sessionID: string }

export type SessionPhaseTransition = {
  readonly state: SessionPhaseState
  readonly phase?: SessionPhase
  readonly accepted?: boolean
  readonly responseStarted?: boolean
  readonly observed?: boolean
}

export const INITIAL_SESSION_PHASE_STATE: SessionPhaseState = Object.freeze({})

export function transitionSessionPhase(state: SessionPhaseState, event: SessionPhaseEvent): SessionPhaseTransition {
  const current = state[event.sessionID]

  if (event.type === "session.deleted") {
    if (!current) return { state }

    return { state: withSession(state, event.sessionID) }
  }

  if (event.type === "execution.outcome.resolved") {
    if (current?.execution?.status !== "ended" || current.execution.eventID !== event.eventID)
      return { state, accepted: false }

    const carried: SessionState = {
      phase: event.resumes ? current.phase : undefined,
      pendingInputs: current.pendingInputs?.length ? current.pendingInputs : undefined,
      shellID: current.shellID,
    }

    return {
      state: withSession(state, event.sessionID, isEmpty(carried) ? undefined : carried),
      accepted: true,
      responseStarted: current.execution.responseStarted,
      observed: current.execution.observed,
    }
  }

  if (event.type === "input.enqueued") {
    if (!event.response || current?.pendingInputs?.includes(event.inputID)) return { state }

    return {
      state: {
        ...state,
        [event.sessionID]: {
          ...current,
          // A prompt from the user is a new turn: a phase kept for a wake that never came must not carry into it.
          phase: event.user && !current?.execution ? undefined : current?.phase,
          pendingInputs: [...(current?.pendingInputs ?? []), event.inputID],
        },
      },
    }
  }

  if (event.type === "input.delivered" || event.type === "input.cancelled") {
    if (!current?.pendingInputs?.includes(event.inputID)) return { state }

    const pendingInputs = current.pendingInputs.filter((id) => id !== event.inputID)

    const nextSession = {
      ...current,
      execution:
        event.type === "input.delivered" && current.execution ? responding(current.execution) : current.execution,
      pendingInputs: pendingInputs.length ? pendingInputs : undefined,
    }

    return { state: withSession(state, event.sessionID, isEmpty(nextSession) ? undefined : nextSession) }
  }

  if (event.type === "execution.started") {
    if (current?.execution?.status === "running" && current.execution.id === event.eventID) return { state }

    return {
      state: {
        ...state,
        [event.sessionID]: {
          // A run that carries on after being resolved as resuming keeps what it was doing; any other new run starts
          // without a phase.
          phase: current?.execution ? undefined : current?.phase,
          pendingInputs: current?.pendingInputs,
          // A standalone shell runs apart from the execution, so its end must still be recognised.
          shellID: current?.shellID,
          execution: { status: "running", id: event.eventID, responseStarted: false },
        },
      },
    }
  }

  if (event.type === "execution.ended") {
    return {
      state: {
        ...state,
        [event.sessionID]: {
          phase: current?.phase,
          pendingInputs: current?.pendingInputs,
          shellID: current?.shellID,
          execution: {
            status: "ended",
            eventID: event.eventID,
            responseStarted: startedResponse(current?.execution),
            observed: current?.execution?.status === "running" || current?.execution?.status === "joined",
          },
        },
      },
    }
  }

  if (event.type === "shell.ended") {
    if (current?.shellID !== event.shellID) return { state, accepted: false }

    const phase: SessionPhase | undefined = startedResponse(current.execution) ? "responding" : undefined
    const nextSession = { ...current, phase, shellID: undefined }

    return {
      state: withSession(state, event.sessionID, isEmpty(nextSession) ? undefined : nextSession),
      phase,
      accepted: true,
    }
  }

  if (event.type === "shell.started") {
    if (current?.phase === "shell" && current.shellID === event.shellID) return { state }

    return {
      state: { ...state, [event.sessionID]: { ...current, phase: "shell", shellID: event.shellID } },
      phase: "shell",
    }
  }

  const phase = MODEL_PHASES[event.type]

  // Model activity makes the run a response. A run this client joined midway has no start event, so it is tracked
  // from its first model activity.
  const execution = responding(current?.execution)

  // The same phase again, or back to the model after a tool, is the same stretch of work: the status stands, so a tool
  // loop is not announced as tool, responding, tool, responding. The run still counts as a response.
  if (current && (current.phase === phase || (current.phase === "tool" && phase === "responding"))) {
    if (execution === current.execution) return { state }

    return { state: { ...state, [event.sessionID]: { ...current, execution } } }
  }

  return {
    state: {
      ...state,
      [event.sessionID]: {
        phase,
        execution,
        shellID: current?.shellID,
        pendingInputs: current?.pendingInputs,
      },
    },
    phase,
  }
}

// The execution once the model is known to be at work.
function responding(execution?: SessionExecution): SessionExecution | undefined {
  if (!execution) return { status: "joined" }

  return execution.status === "running" && !execution.responseStarted
    ? { ...execution, responseStarted: true }
    : execution
}

function startedResponse(execution?: SessionExecution) {
  return execution?.status === "joined" || (execution?.status === "running" && execution.responseStarted)
}

function isEmpty(session: SessionState) {
  return !session.phase && !session.execution && !session.pendingInputs && !session.shellID
}

// Sets the session's entry, or drops it when there is nothing left to track.
function withSession(state: SessionPhaseState, sessionID: string, session?: SessionState) {
  if (session) return { ...state, [sessionID]: session }

  return Object.fromEntries(Object.entries(state).filter(([id]) => id !== sessionID))
}

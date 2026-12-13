/** One model a test asks for, named as the provider and model the request uses. */
export type ModelTestKey = {
  readonly providerID: string
  readonly modelID: string
}

export type ModelTestResult = { readonly type: "passed" } | { readonly type: "failed"; readonly message: string }

/** What the buttons and rows read: the last result of each model, the models still to test, and the one running. */
export type ModelTestState = {
  readonly results: Readonly<Record<string, ModelTestResult>>
  readonly queue: readonly ModelTestKey[]
  readonly active?: { readonly key: ModelTestKey; readonly attempt: number }
  readonly attempt: number
}

export type ModelTestEvent =
  /** Tests the keys, in order, unless they are already queued or running. */
  | { readonly type: "tests.requested"; readonly keys: readonly ModelTestKey[] }
  /** The driver claims the head of the queue. */
  | { readonly type: "test.started" }
  | { readonly type: "test.settled"; readonly attempt: number; readonly result: ModelTestResult }
  | { readonly type: "disposed" }

const EMPTY: ModelTestResult | undefined = undefined

export function createModelTestState(): ModelTestState {
  return { results: {}, queue: [], attempt: 0 }
}

export function modelTestKey(key: ModelTestKey) {
  // A model ID may contain any character, so a delimiter alone could let two keys collide.
  return JSON.stringify([key.providerID, key.modelID])
}

export function modelTestResult(state: ModelTestState, key: ModelTestKey) {
  return state.results[modelTestKey(key)] ?? EMPTY
}

/** Whether this model waits or runs now, so its row shows progress instead of a previous result. */
export function modelTestRunning(state: ModelTestState, key: ModelTestKey) {
  const name = modelTestKey(key)
  if (state.active && modelTestKey(state.active.key) === name) return true
  return state.queue.some((queued) => modelTestKey(queued) === name)
}

/** Whether any test waits or runs, so a provider's tests are not queued twice. */
export function modelTestBusy(state: ModelTestState) {
  return state.active !== undefined || state.queue.length > 0
}

export function transitionModelTest(state: ModelTestState, event: ModelTestEvent): ModelTestState {
  if (event.type === "disposed") {
    if (state.active === undefined && state.queue.length === 0) return state
    return { ...state, active: undefined, queue: [] }
  }

  if (event.type === "tests.requested") {
    const current = new Set(state.queue.map(modelTestKey))
    if (state.active) current.add(modelTestKey(state.active.key))
    const added = event.keys.filter((key) => {
      const name = modelTestKey(key)
      if (current.has(name)) return false
      current.add(name)
      return true
    })
    if (added.length === 0) return state

    // A new request starts this model over, so the row shows progress instead of the previous answer.
    const results = { ...state.results }
    for (const key of added) delete results[modelTestKey(key)]

    return { ...state, results, queue: [...state.queue, ...added] }
  }

  if (event.type === "test.started") {
    if (state.active !== undefined || state.queue.length === 0) return state
    const [key, ...queue] = state.queue
    if (!key) return state
    return { ...state, queue, active: { key, attempt: state.attempt + 1 }, attempt: state.attempt + 1 }
  }

  // A result that arrives after the run was disposed or a newer run took over belongs to neither row.
  if (state.active === undefined || state.active.attempt !== event.attempt) return state
  return {
    ...state,
    results: { ...state.results, [modelTestKey(state.active.key)]: event.result },
    active: undefined,
  }
}

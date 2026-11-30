import { describe, expect, test } from "bun:test"
import {
  createConfigEditState,
  transitionConfigEdit,
  type ConfigEditEvent,
  type ConfigEditState,
} from "./provider-config-machine"

const add = { providerID: "provider-a", modelID: "model-1", add: true }
const remove = { providerID: "provider-a", modelID: "model-2", add: false }

function run(events: readonly ConfigEditEvent[], state: ConfigEditState = createConfigEditState()) {
  return events.reduce<{ state: ConfigEditState; effects: unknown[] }>(
    (current, event) => {
      const next = transitionConfigEdit(current.state, event)

      return { state: next.state, effects: [...current.effects, ...next.effects] }
    },
    { state, effects: [] },
  )
}

describe("provider config edits", () => {
  test("a request claims the write and reports it as an effect", () => {
    const result = run([{ type: "edit.requested", edit: add }])

    expect(result.state).toEqual({ status: "writing", attempt: 1, edit: add })
    expect(result.effects).toEqual([{ type: "write", attempt: 1, edit: add }])
  })

  test("only one write runs at a time", () => {
    const result = run([
      { type: "edit.requested", edit: add },
      { type: "edit.requested", edit: remove },
    ])

    expect(result.state).toEqual({ status: "writing", attempt: 1, edit: add })
    expect(result.effects).toHaveLength(1)
  })

  test("a settled write returns to idle, and a stale one is ignored", () => {
    const settled = run([
      { type: "edit.requested", edit: add },
      { type: "edit.settled", attempt: 1 },
    ])
    expect(settled.state).toEqual({ status: "idle", attempt: 1 })

    const stale = run([
      { type: "edit.requested", edit: add },
      { type: "edit.settled", attempt: 2 },
    ])
    expect(stale.state).toMatchObject({ status: "writing", edit: add })
  })

  test("a write after a disposal is dropped", () => {
    const result = run([
      { type: "edit.requested", edit: add },
      { type: "disposed" },
      { type: "edit.requested", edit: remove },
      { type: "edit.settled", attempt: 1 },
    ])

    expect(result.state).toEqual({ status: "disposed" })
    expect(result.effects).toHaveLength(1)
  })
})

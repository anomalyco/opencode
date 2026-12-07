import { describe, expect, test } from "bun:test"
import {
  createModelPaintState,
  painting,
  suppressesClick,
  transitionModelPaint,
  type ModelPaintEvent,
  type ModelPaintState,
  type ModelPaintTransition,
} from "./paint-machine"

function run(events: ModelPaintEvent[], state: ModelPaintState = createModelPaintState()) {
  const initial: ModelPaintTransition = { state, effects: [] }

  return events.reduce((acc, event) => {
    const result = transitionModelPaint(acc.state, event)

    return { state: result.state, effects: [...acc.effects, ...result.effects] }
  }, initial)
}

describe("model paint machine", () => {
  test("a drag paints every crossed row with the pressed row's new value, once each", () => {
    const result = run([
      { type: "row.pressed", pointerId: 1, key: "a:1", visible: true },
      { type: "row.entered", pointerId: 1, key: "a:1" },
      { type: "row.entered", pointerId: 1, key: "a:2" },
      { type: "row.entered", pointerId: 1, key: "a:2" },
      { type: "row.entered", pointerId: 1, key: "b:1" },
      { type: "pointer.released", pointerId: 1 },
      { type: "row.entered", pointerId: 1, key: "b:2" },
    ])

    expect(result.effects.map((effect) => [effect.key, effect.visible])).toEqual([
      ["a:1", false],
      ["a:2", false],
      ["b:1", false],
    ])
    expect(painting(result.state)).toBe(false)
    expect(suppressesClick(result.state)).toBe(true)

    const consumed = transitionModelPaint(result.state, { type: "click.consumed" })
    expect(suppressesClick(consumed.state)).toBe(false)
    expect(consumed.state).toBe(createModelPaintState())
  })

  test("another pointer neither starts a second paint nor ends or extends the current one", () => {
    const result = run([
      { type: "row.pressed", pointerId: 1, key: "a:1", visible: false },
      { type: "row.pressed", pointerId: 2, key: "a:2", visible: false },
      { type: "pointer.ignored" },
      { type: "row.entered", pointerId: 2, key: "a:3" },
      { type: "pointer.released", pointerId: 2 },
      { type: "pointer.cancelled", pointerId: 2 },
      { type: "row.entered", pointerId: 1, key: "a:4" },
    ])

    expect(result.effects.map((effect) => [effect.key, effect.visible])).toEqual([
      ["a:1", true],
      ["a:4", true],
    ])
    expect(painting(result.state)).toBe(true)
  })

  test("pointer cancellation ends painting without suppressing a later click", () => {
    const cancelled = run([
      { type: "row.pressed", pointerId: 1, key: "a:1", visible: true },
      { type: "pointer.cancelled", pointerId: 1 },
      { type: "row.entered", pointerId: 1, key: "a:2" },
    ])

    expect(painting(cancelled.state)).toBe(false)
    expect(suppressesClick(cancelled.state)).toBe(false)
    expect(cancelled.effects).toEqual([{ type: "visibility.set", key: "a:1", visible: false }])
  })

  test("a non-paint press clears leftover click suppression from a release that produced no click", () => {
    const released = run([
      { type: "row.pressed", pointerId: 1, key: "a:1", visible: false },
      { type: "pointer.released", pointerId: 1 },
    ])

    expect(suppressesClick(released.state)).toBe(true)

    const ignored = transitionModelPaint(released.state, { type: "pointer.ignored" })
    expect(suppressesClick(ignored.state)).toBe(false)
    expect(ignored.state).toBe(createModelPaintState())
  })

  test("disposing ends a paint, and idle ignores events that need a paint", () => {
    const disposed = run([
      { type: "row.pressed", pointerId: 1, key: "a:1", visible: false },
      { type: "disposed" },
      { type: "row.entered", pointerId: 1, key: "a:2" },
    ])

    expect(disposed.state).toBe(createModelPaintState())
    expect(disposed.effects).toHaveLength(1)

    const idle = createModelPaintState()

    expect(transitionModelPaint(idle, { type: "pointer.released", pointerId: 1 }).state).toBe(idle)
    expect(transitionModelPaint(idle, { type: "pointer.cancelled", pointerId: 1 }).state).toBe(idle)
    expect(transitionModelPaint(idle, { type: "click.consumed" }).state).toBe(idle)
    expect(transitionModelPaint(idle, { type: "disposed" }).state).toBe(idle)
  })
})

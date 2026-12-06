import { describe, expect, test } from "bun:test"
import { choice, knob, text, toggle } from "knobs"
import { knobArgs, labEntry, labFields, stateArgs } from "./catalog"

const source = `
export default { title: "Lab/Docks" }
export const Empty = {}
export const QueueThree = { name: "Queue 3", args: { queued: 3 } }
export const Answered = { args: { queued: 2, question: false } }
`

const module = {
  default: {
    title: "Lab/Docks",
    args: { queued: 0, question: false, size: "normal", label: "Send" },
    argTypes: {
      size: { control: "select", options: ["small", "normal"] },
      queued: { control: { type: "range", max: 6 } },
    },
  },
  Answered: { args: { queued: 2, question: false } },
  Empty: {},
  QueueThree: { name: "Queue 3", args: { queued: 3 } },
}

describe("labEntry", () => {
  test("keeps the states in source order, each over the meta's args", () => {
    const entry = labEntry("docks.lab.tsx", module, source)

    expect(entry.states.map((state) => state.name)).toEqual(["Empty", "Queue 3", "Answered"])
    expect(stateArgs(entry, 1)).toEqual({ queued: 3, question: false, size: "normal", label: "Send" })
  })
})

describe("labFields", () => {
  test("types each arg by its argType, else by its value", () => {
    const entry = labEntry("docks.lab.tsx", module, source)
    const fields = labFields(entry)

    expect(fields).toEqual({
      size: choice("normal", ["small", "normal"]),
      queued: knob(0, { min: 0, max: 6, step: 1 }),
      question: toggle(false, { random: true }),
      label: text("Send"),
    })
    expect(knobArgs(fields, stateArgs(entry, 1))).toEqual({ size: "normal", queued: 3, question: false, label: "Send" })
  })
})

test("labels and groups each knob as its argType's name and table say", () => {
  const entry = labEntry(
    "rows.lab.tsx",
    {
      default: {
        args: { gap: "2", dense: false },
        argTypes: {
          gap: {
            options: ["1", "2"],
            name: "Row gap",
            table: { category: "Rows", subcategory: "Spacing" },
            control: { type: "select", labels: { "1": "4px", "2": "8px" } },
          },
          dense: { name: "Dense", table: { category: "Rows" } },
        },
      },
    },
    "",
  )

  expect(labFields(entry)).toEqual({
    gap: choice("2", ["1", "2"], {
      label: "Row gap",
      group: "Rows",
      subsection: "Spacing",
      labels: { "1": "4px", "2": "8px" },
    }),
    dense: toggle(false, { random: true, label: "Dense", group: "Rows" }),
  })
})

test("starts each knob at the first state's value", () => {
  const entry = labEntry(
    "spinner.lab.tsx",
    { default: { args: { variant: "radar" } }, Today: { args: { variant: "today" } }, Radar: {} },
    "export const Today = {}\nexport const Radar = {}",
  )

  expect(labFields(entry).variant).toEqual(text("today"))
})

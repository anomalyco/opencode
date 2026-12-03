import { afterEach, expect, test } from "bun:test"
import { changedArgs, loadSavedArgs, saveArgs } from "./saved-args"

afterEach(() => localStorage.clear())

test("keeps each state's changed args per page, and forgets a state once nothing differs", () => {
  saveArgs("rows.lab.tsx", "Compact", { gap: "2" })
  saveArgs("rows.lab.tsx", "Detailed", { dense: true })
  saveArgs("other.lab.tsx", "Compact", { size: 3 })

  expect(loadSavedArgs("rows.lab.tsx")).toEqual({ Compact: { gap: "2" }, Detailed: { dense: true } })

  saveArgs("rows.lab.tsx", "Compact", {})

  expect(loadSavedArgs("rows.lab.tsx")).toEqual({ Detailed: { dense: true } })
  expect(loadSavedArgs("other.lab.tsx")).toEqual({ Compact: { size: 3 } })
})

test("reads nothing from a missing or unreadable record", () => {
  expect(loadSavedArgs("rows.lab.tsx")).toEqual({})

  localStorage.setItem("opencode.lab.args.v1:rows.lab.tsx", "{not json")

  expect(loadSavedArgs("rows.lab.tsx")).toEqual({})
})

test("changedArgs keeps only the values that differ from the state's", () => {
  expect(changedArgs({ gap: "2", dense: false, size: 3 }, { gap: "1", dense: false, size: 3 })).toEqual({ gap: "2" })
})

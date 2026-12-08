import { describe, expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { draftSelection } from "./selection"
import type { Selection } from "./selection-machine"
import { createTabMemory } from "@/shell/tabs/memory"
import { tabKey, type Tab } from "@/shell/tabs/tabs"
import { ServerConnection } from "@/runtime/server/registry"

const server = ServerConnection.Key.make("local\nhttp://localhost:4096")
const draft: Tab = { type: "draft", draftID: "draft-1", server, directory: "/project" }
const selection: Selection = { agent: "plan", choice: { providerID: "p", modelID: "m", variant: { type: "inherit" } }, choices: {} }

describe("draftSelection", () => {
  test("keeps a draft's agent and model across a provider remount and drops them when the tab closes", () => {
    createRoot((dispose) => {
      const memory = createTabMemory(null)
      const tabs = {
        store: [draft],
        state: <T,>(tab: Tab, name: string, init: () => T) => memory.ensure(tabKey(tab), name, init),
      }

      const [, set] = createRoot(() => draftSelection(tabs, "draft-1"))
      set(selection)

      const [remounted] = createRoot(() => draftSelection(tabs, "draft-1"))
      expect(remounted()).toEqual(selection)

      const [other] = draftSelection(tabs, "draft-2")
      expect(other()).toBeUndefined()

      memory.remove(tabKey(draft))
      const [reopened] = draftSelection(tabs, "draft-1")
      expect(reopened()).toBeUndefined()

      memory.dispose()
      dispose()
    })
  })
})

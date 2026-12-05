import { describe, expect, it } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/schema/provider"

const ref = (providerID: string, id: string) =>
  Model.Ref.make({ providerID: Provider.ID.make(providerID), id: Model.ID.make(id) })

const agent = (fallback?: Model.Ref[]) => ({
  ...Agent.Info.default(Agent.ID.make("fallback-test")),
  ...(fallback === undefined ? {} : { fallback }),
})

describe("SessionRunnerModel.fallback", () => {
  it("keeps the selected model when there was no retry", () => {
    expect(SessionRunnerModel.fallback(agent([ref("a", "one")]), undefined)).toBeUndefined()
  })

  it("keeps the selected model when the agent has no fallbacks", () => {
    expect(SessionRunnerModel.fallback(agent(), 2)).toBeUndefined()
    expect(SessionRunnerModel.fallback(agent([]), 2)).toBeUndefined()
  })

  it("uses the first fallback on the first retry", () => {
    expect(SessionRunnerModel.fallback(agent([ref("a", "one"), ref("b", "two")]), 2)?.id).toBe(Model.ID.make("one"))
  })

  it("walks the list on later retries", () => {
    expect(SessionRunnerModel.fallback(agent([ref("a", "one"), ref("b", "two")]), 3)?.id).toBe(Model.ID.make("two"))
  })

  it("reuses the last fallback once the list is exhausted", () => {
    expect(SessionRunnerModel.fallback(agent([ref("a", "one"), ref("b", "two")]), 99)?.id).toBe(Model.ID.make("two"))
  })
})

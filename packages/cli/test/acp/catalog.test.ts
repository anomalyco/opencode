import { describe, expect, test } from "bun:test"
import { currentValue } from "./select-options"
import { durableEvent, rpcError, secondModel, startSession, startWire } from "./wire-fixture"

describe("acp catalog and config options over the wire", () => {
  test("switches model, effort, and mode against the warm catalog", async () => {
    await using acp = await startWire()
    acp.server.catalog.models.push({ ...secondModel, providerID: "test/sub" })
    await acp.initialize()
    const sessionId = (await acp.newSession()).sessionId
    const set = (configId: string, value: string) =>
      acp.request("session/set_config_option", { sessionId, configId, value })

    const selectedModel = await set("model", "test/second-model")
    const selectedEffort = await set("effort", "medium")
    const selectedMode = await set("mode", "plan")
    await acp.request("session/set_mode", { sessionId, modeId: "build" })

    expect(currentValue(selectedModel, "model")).toBe("test/second-model")
    expect(currentValue(selectedModel, "effort")).toBe("default")
    expect(currentValue(selectedEffort, "effort")).toBe("medium")
    expect(currentValue(selectedMode, "mode")).toBe("plan")
    expect(acp.server.selections).toEqual([
      { sessionID: sessionId, model: { providerID: "test", id: secondModel.id } },
      { sessionID: sessionId, model: { providerID: "test", id: secondModel.id, variant: "medium" } },
      { sessionID: sessionId, agent: "plan" },
      { sessionID: sessionId, agent: "build" },
    ])

    expect(await rpcError(set("effort", "maximum"))).toMatchObject({ code: -32602, data: { effort: "maximum" } })
    expect(await rpcError(set("mode", "missing"))).toMatchObject({ code: -32602, data: { mode: "missing" } })
    expect(await rpcError(set("missing", "value"))).toMatchObject({ code: -32602, data: { configId: "missing" } })
    expect(await rpcError(set("model", "test/missing-model"))).toMatchObject({
      code: -32602,
      data: { modelId: "test/missing-model" },
    })
    const overlap = "test/sub/second-model"
    expect(currentValue(await set("model", overlap), "model")).toBe(overlap)
    expect(currentValue(await set("model", `${overlap}/low`), "effort")).toBe("low")
  })

  test("reports the default agent's pinned model and variant for a new session (#71008)", async () => {
    await using acp = await startWire()
    const [build] = acp.server.catalog.agents
    if (!build) throw new Error("missing build agent")
    acp.server.catalog.agents[0] = { ...build, model: { providerID: "test", id: secondModel.id, variant: "medium" } }
    await acp.initialize()
    const session = await acp.newSession()

    expect(currentValue(session, "model")).toBe("test/second-model")
    expect(currentValue(session, "effort")).toBe("medium")
  })

  test("keeps the previous selection when a model or agent switch fails (#59789)", async () => {
    const failing = new Set<string>()
    await using acp = await startSession({
      fetch: (request) => {
        const kind = request.path.split("/").at(-1) ?? ""
        if (request.method !== "POST" || !failing.delete(kind)) return undefined
        return Response.json({ _tag: "ServiceUnavailableError", message: "unavailable" }, { status: 503 })
      },
    })
    const set = (configId: string, value: string) =>
      acp.request("session/set_config_option", { sessionId: acp.sessionId, configId, value })
    await set("effort", "high")
    failing.add("model").add("agent")

    await rpcError(set("model", "test/second-model"))
    await rpcError(set("mode", "plan"))
    const selected = await set("effort", "high")

    expect(currentValue(selected, "model")).toBe("test/test-model")
    expect(currentValue(selected, "effort")).toBe("high")
    expect(currentValue(selected, "mode")).toBe("build")
  })

  test("answers with the newest selection when an earlier switch's echo lands late (#60316)", async () => {
    await using acp = await startSession()
    const sessionID = acp.sessionId
    const set = (configId: string, value: string) =>
      acp.request("session/set_config_option", { sessionId: sessionID, configId, value })
    const echo = (id: string, variant?: string) =>
      durableEvent("session.model.selected", {
        sessionID,
        model: { providerID: "test", id, ...(variant ? { variant } : {}) },
      })

    await set("model", "test/second-model")
    await set("model", "test/test-model")
    acp.server.send(
      echo("second-model"),
      // Selection and title events share one stream, so the title arriving means the echo was seen.
      durableEvent("session.renamed", { sessionID, title: "seen" }),
    )
    await acp.waitForUpdate((item) => item.update.sessionUpdate === "session_info_update")
    const selected = await set("effort", "high")

    expect(currentValue(selected, "model")).toBe("test/test-model")
    expect(currentValue(selected, "effort")).toBe("high")
    expect(acp.updates.filter((item) => item.update.sessionUpdate === "config_option_update")).toEqual([])

    // Once its own switches are echoed, another client's switch still reaches this one.
    acp.server.send(echo("test-model"), echo("test-model", "high"), echo("second-model"))
    const update = await acp.waitForUpdate((item) => item.update.sessionUpdate === "config_option_update")
    expect(
      currentValue(update.update.sessionUpdate === "config_option_update" ? update.update : undefined, "model"),
    ).toBe("test/second-model")
  })

  test("mirrors the mode option as ACP modes and reports another client's switch (#68548)", async () => {
    await using acp = await startWire()
    await acp.initialize()
    const session = await acp.newSession()
    expect(currentValue(session, "mode")).toBe("build")
    expect(session.modes).toEqual({
      currentModeId: "build",
      availableModes: [
        { id: "build", name: "Build" },
        { id: "plan", name: "Plan", description: "Plan first" },
      ],
    })

    acp.server.send(durableEvent("session.agent.selected", { sessionID: session.sessionId, agent: "plan" }))
    const update = await acp.waitForUpdate((item) => item.update.sessionUpdate === "current_mode_update")
    expect(update.update).toEqual({ sessionUpdate: "current_mode_update", currentModeId: "plan" })
  })

  test("answers the first session after a cold location activates its plugins (#52729, #52472)", async () => {
    await using acp = await startWire()
    const plugins = acp.server.catalog.plugins.splice(0)
    acp.server.catalog.models.splice(1)
    await acp.initialize()
    // Activation lands once the agent has seen the cold location's empty plugin list.
    const activated = acp
      .until(() => acp.server.requests.some((request) => request.path === "/api/plugin"), "a cold plugin read")
      .then(() => {
        acp.server.catalog.plugins.push(...plugins)
        acp.server.catalog.models.push(secondModel)
      })

    const session = await acp.newSession()
    const selected = await acp.request("session/set_config_option", {
      sessionId: session.sessionId,
      configId: "model",
      value: "test/second-model",
    })
    await activated

    expect(session.configOptions).toContainEqual(
      expect.objectContaining({
        id: "model",
        options: [
          { value: "test/second-model", name: "Test Provider / Second Model" },
          { value: "test/test-model", name: "Test Provider / Test Model" },
        ],
      }),
    )
    expect(currentValue(selected, "model")).toBe("test/second-model")
  })

  test("honors model configured default effort on new sessions and model switches", async () => {
    await using acp = await startWire()
    const [first] = acp.server.catalog.models
    if (!first) throw new Error("missing first model")
    acp.server.catalog.models[0] = {
      ...first,
      variants: [{ id: "low" }, { id: "high" }],
      settings: { reasoningEffort: "high" },
    }
    acp.server.catalog.models[1] = { ...secondModel, experimental: { defaultVariant: "medium" } }
    await acp.initialize()

    const session = await acp.newSession()
    const initialEffort = session.configOptions?.find((option) => option.id === "effort")
    expect(initialEffort).toMatchObject({
      currentValue: "high",
      options: [
        { value: "low", name: "Low" },
        { value: "high", name: "High" },
      ],
    })

    const switched = await acp.request("session/set_config_option", {
      sessionId: session.sessionId,
      configId: "model",
      value: "test/second-model",
    })
    const switchedEffort = switched.configOptions?.find((option) => option.id === "effort")
    expect(switchedEffort).toMatchObject({
      currentValue: "medium",
      options: [
        { value: "low", name: "Low" },
        { value: "medium", name: "Medium" },
      ],
    })
  })
})

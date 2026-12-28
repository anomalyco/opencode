import { describe, expect, test } from "bun:test"
import { homeFooterVisibility } from "../../src/feature-plugins/home/footer"

describe("home footer visibility", () => {
  test("keeps failure labels readable at the minimum supported width", () => {
    expect(homeFooterVisibility(44)).toEqual({
      connectHint: false,
      mcpCommand: false,
      pluginCommand: false,
      version: false,
    })
  })

  test("adds secondary hints as space becomes available", () => {
    expect(homeFooterVisibility(64)).toEqual({
      connectHint: true,
      mcpCommand: true,
      pluginCommand: false,
      version: true,
    })
    expect(homeFooterVisibility(80)).toEqual({
      connectHint: true,
      mcpCommand: true,
      pluginCommand: true,
      version: true,
    })
  })
})

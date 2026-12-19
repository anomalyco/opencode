import { expect, test } from "bun:test"
import { applyServiceEnvironment } from "../src/services/service-environment"

test("a managed service drops caller config overrides and applies its saved environment", () => {
  const environment: Record<string, string | undefined> = {
    OPENCODE_CONFIG: "caller.json",
    OPENCODE_CONFIG_DIR: "caller",
    OPENCODE_CONFIG_CONTENT: "{}",
    OPENCODE_CONFIG_PROJECT_DISABLE: "1",
    OPENCODE_DISABLE_PROJECT_CONFIG: "1",
    OPENCODE_DISABLE_CLAUDE_CODE: "1",
    OPENCODE_DISABLE_CLAUDE_CODE_PROMPT: "0",
    OPENCODE_DISABLE_CLAUDE_CODE_SKILLS: "1",
    XDG_STATE_HOME: "state",
    EXTRA_SETTING: "caller",
    OTHER_SETTING: "keep",
  }

  applyServiceEnvironment(environment, {
    OPENCODE_CONFIG_DIR: "saved",
    OPENCODE_DISABLE_CLAUDE_CODE_PROMPT: "1",
    EXTRA_SETTING: "saved",
  })

  expect(environment).toEqual({
    OPENCODE_CONFIG_DIR: "saved",
    OPENCODE_DISABLE_CLAUDE_CODE_PROMPT: "1",
    XDG_STATE_HOME: "state",
    EXTRA_SETTING: "saved",
    OTHER_SETTING: "keep",
  })
})

test("an unconfigured managed service keeps its defaults", () => {
  const environment: Record<string, string | undefined> = { OPENCODE_CONFIG_DIR: "caller", OPENCODE_CONFIG_CONTENT: "{}", EXTRA_SETTING: "keep" }

  applyServiceEnvironment(environment, undefined)

  expect(environment).toEqual({ EXTRA_SETTING: "keep" })
})

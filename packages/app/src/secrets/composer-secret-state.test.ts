import { afterEach, expect, test } from "bun:test"
import { composerSecrets, secretScopeKey } from "./composer-secret-state"

afterEach(() => {
  composerSecrets.reset()
})

test("isolates inline secret drafts and attached chips per session scope", () => {
  const scopeA = secretScopeKey("ses_a", "/repo/a")
  const scopeB = secretScopeKey("ses_b", "/repo/b")

  composerSecrets.open(scopeA, { mode: "add", name: "ELEVENLABS_API_KEY" })
  composerSecrets.attach(scopeA, { name: "ELEVENLABS_API_KEY", scope: "project", projectID: "proj_a" })

  expect(composerSecrets.draft(scopeA)).toEqual({
    mode: "add",
    name: "ELEVENLABS_API_KEY",
    scope: undefined,
    projectID: undefined,
  })
  expect(composerSecrets.draft(scopeB)).toBeUndefined()
  expect(composerSecrets.attached(scopeA)).toHaveLength(1)
  expect(composerSecrets.attached(scopeB)).toHaveLength(0)

  composerSecrets.detach(scopeA, "ELEVENLABS_API_KEY")
  expect(composerSecrets.attached(scopeA)).toHaveLength(0)

  composerSecrets.restore(scopeA, [{ name: "ELEVENLABS_API_KEY", scope: "project", projectID: "proj_a" }])
  expect(composerSecrets.attached(scopeA)).toEqual([
    { name: "ELEVENLABS_API_KEY", scope: "project", projectID: "proj_a" },
  ])
})

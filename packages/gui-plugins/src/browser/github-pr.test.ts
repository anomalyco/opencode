import { describe, expect, test } from "bun:test"
import { createGitHubPRCache, decodeGitHubPR, parseGitHubPR, type PullRequestRef } from "./github-pr"

describe("parseGitHubPR", () => {
  test("parses valid GitHub PR URLs including subpaths", () => {
    expect(parseGitHubPR("https://github.com/anomalyco/opencode/pull/66835")).toEqual({
      owner: "anomalyco",
      repo: "opencode",
      number: 66835,
      key: "anomalyco/opencode#66835",
    })
    expect(parseGitHubPR("https://www.github.com/AnomalyCo/OpenCode/pull/42/files?w=1#diff")).toEqual({
      owner: "AnomalyCo",
      repo: "OpenCode",
      number: 42,
      key: "anomalyco/opencode#42",
    })
  })

  test("rejects non-PR, reserved, and credentialed URLs", () => {
    expect(parseGitHubPR("https://github.com/anomalyco/opencode/issues/42")).toBeUndefined()
    expect(parseGitHubPR("https://github.com/settings/tokens/pull/1")).toBeUndefined()
    expect(parseGitHubPR("https://user:pass@github.com/anomalyco/opencode/pull/1")).toBeUndefined()
    expect(parseGitHubPR("https://gitlab.com/org/repo/pull/1")).toBeUndefined()
  })
})

describe("decodeGitHubPR", () => {
  test("decodes open, draft, merged, and closed PR states", () => {
    expect(decodeGitHubPR(JSON.stringify({ state: "open", draft: false, merged: false, title: "Fix bug" }))).toEqual({
      status: "open",
      title: "Fix bug",
    })
    expect(decodeGitHubPR(JSON.stringify({ state: "open", draft: true, merged: false, title: "WIP" }))).toEqual({
      status: "draft",
      title: "WIP",
    })
    expect(decodeGitHubPR(JSON.stringify({ state: "closed", merged: true, title: "Shipped" }))).toEqual({
      status: "merged",
      title: "Shipped",
    })
    expect(decodeGitHubPR(JSON.stringify({ state: "closed", merged: false, title: "Dropped" }))).toEqual({
      status: "closed",
      title: "Dropped",
    })
    expect(decodeGitHubPR(JSON.stringify({ message: "Not Found" }))).toBeUndefined()
  })
})

describe("createGitHubPRCache", () => {
  test("deduplicates in-flight requests, caches results within TTL, and refreshes after TTL", async () => {
    let time = 1_000
    const calls: PullRequestRef[] = []

    const cache = createGitHubPRCache(
      async (ref) => {
        calls.push(ref)

        return { status: "merged", title: `PR ${ref.number}` }
      },
      () => time,
    )

    const url = "https://github.com/anomalyco/opencode/pull/66364"
    cache.load(url)
    cache.load(url)
    await Promise.resolve()
    await Promise.resolve()

    expect(calls).toHaveLength(1)
    expect(cache.read(url)).toEqual({ status: "merged", title: "PR 66364" })

    // Still fresh within 5m TTL
    time += 60_000
    cache.load(url)
    expect(calls).toHaveLength(1)

    // Refreshes once TTL expires
    time += 5 * 60 * 1000
    cache.load(url)
    await Promise.resolve()
    expect(calls).toHaveLength(2)
  })

  test("negative-caches 404/private repos within TTL", async () => {
    let time = 1_000
    let count = 0

    const cache = createGitHubPRCache(
      async () => {
        count += 1

        return undefined
      },
      () => time,
    )

    const url = "https://github.com/private-org/secret/pull/9"
    cache.load(url)
    await Promise.resolve()
    await Promise.resolve()

    expect(count).toBe(1)
    expect(cache.read(url)).toBeUndefined()

    time += 60_000
    cache.load(url)
    expect(count).toBe(1)
  })
})

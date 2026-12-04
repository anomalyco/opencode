import { describe, expect, test } from "bun:test"
import type { FormInfo, PermissionRequest, SessionInfo } from "@opencode/client/promise"
import { sessionPermissionRequest, sessionFormRequest, sessionTreeIDs } from "@/session/requests/session-request-tree"

// SAFETY: the request tree reads only a session's id and parentID.
const session = (input: { id: string; parentID?: string }) =>
  ({
    id: input.id,
    parentID: input.parentID,
  }) as SessionInfo

// SAFETY: the request tree reads only a permission's id and sessionID.
const permission = (id: string, sessionID: string) =>
  ({
    id,
    sessionID,
  }) as PermissionRequest

// SAFETY: the request tree reads only a form's id, sessionID, and metadata kind.
const question = (id: string, sessionID: string) =>
  ({
    id,
    sessionID,
    title: "Questions",
    metadata: { kind: "question" },
    fields: [{ key: "q0", type: "string" }],
  }) as FormInfo

describe("sessionTreeIDs", () => {
  test("returns only the current session and its descendants", () => {
    const sessions = [
      session({ id: "root" }),
      session({ id: "child", parentID: "root" }),
      session({ id: "grand", parentID: "child" }),
      session({ id: "sibling", parentID: "root" }),
      session({ id: "other" }),
    ]

    expect(sessionTreeIDs(sessions, "child")).toEqual(["child", "grand"])
    expect(sessionTreeIDs(sessions, "root")).toEqual(["root", "child", "sibling", "grand"])
    expect(sessionTreeIDs(sessions)).toEqual([])
  })
})

const tree = [
  session({ id: "root" }),
  session({ id: "child", parentID: "root" }),
  session({ id: "grand", parentID: "child" }),
  session({ id: "other" }),
]

const search = (id: string, sessionID: string) => ({
  ...question(id, sessionID),
  metadata: { kind: "websearch.provider" },
})

describe("sessionPermissionRequest", () => {
  const siblings = [
    session({ id: "root" }),
    session({ id: "first", parentID: "root" }),
    session({ id: "second", parentID: "root" }),
  ]

  test("keeps the shown request when a request arrives in an earlier session of the tree", () => {
    const shown = sessionPermissionRequest(siblings, { second: [permission("perm-second", "second")] }, "root")
    expect(shown?.id).toBe("perm-second")

    const requests = { first: [permission("perm-first", "first")], second: [permission("perm-second", "second")] }
    expect(sessionPermissionRequest(siblings, requests, "root", undefined, shown?.id)?.id).toBe("perm-second")
    expect(sessionPermissionRequest(siblings, { first: requests.first }, "root", undefined, shown?.id)?.id).toBe(
      "perm-first",
    )
  })

  test("drops the shown request once it is filtered out or outside the tree", () => {
    const requests = { root: [permission("perm-root", "root")], other: [permission("perm-other", "other")] }
    expect(sessionPermissionRequest(tree, requests, "root", (item) => item.id !== "perm-other", "perm-other")?.id).toBe(
      "perm-root",
    )
    expect(sessionPermissionRequest(tree, requests, "root", undefined, "perm-other")?.id).toBe("perm-root")
  })

  const both = { root: [permission("perm-root", "root")], child: [permission("perm-child", "child")] }

  test.each([
    ["prefers the current session permission", both, undefined, "perm-root"],
    [
      "returns a nested child permission",
      { grand: [permission("perm-grand", "grand")], other: [permission("perm-other", "other")] },
      undefined,
      "perm-grand",
    ],
    [
      "returns undefined without a matching tree permission",
      { other: [permission("perm-other", "other")] },
      undefined,
      undefined,
    ],
    [
      "skips filtered permissions in the current tree",
      both,
      (item: PermissionRequest) => item.id !== "perm-root",
      "perm-child",
    ],
    ["returns undefined when all tree permissions are filtered out", both, () => false, undefined],
  ])("%s", (_name, permissions, include, id) => {
    expect(sessionPermissionRequest(tree, permissions, "root", include)?.id).toBe(id)
  })
})

describe("sessionFormRequest", () => {
  test.each([
    [
      "prefers the current session question",
      { root: [question("q-root", "root")], child: [question("q-child", "child")] },
      "q-root",
    ],
    ["returns a nested child question", { grand: [question("q-grand", "grand")] }, "q-grand"],
    [
      "skips unsupported forms",
      { root: [{ ...question("form", "root"), metadata: { kind: "integration" } }] },
      undefined,
    ],
    ["finds web search consent in a nested child session", { child: [search("search", "child")] }, "search"],
    [
      "finds an MCP elicitation in the current session",
      { root: [{ ...question("mcp", "root"), metadata: { kind: "mcp-elicitation", server: "release" } }] },
      "mcp",
    ],
    [
      "keeps web search ahead of a later question",
      { root: [search("search", "root"), question("q", "root")] },
      "search",
    ],
    ["keeps a question ahead of a later web search", { root: [question("q", "root"), search("search", "root")] }, "q"],
    [
      "keeps the current session ahead of a child question",
      { root: [search("search", "root")], child: [question("q", "child")] },
      "search",
    ],
  ])("%s", (_name, forms, id) => {
    expect(sessionFormRequest(tree, forms, "root")?.id).toBe(id)
  })
})

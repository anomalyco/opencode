import { describe, expect, test } from "bun:test"
import type { VcsGraphCommit } from "@opencode/client/promise"
import { layoutGraph, PRIMARY_COLOR } from "./layout"

const commit = (hash: string, parents: string[] = []): VcsGraphCommit => ({
  hash,
  parents,
  refs: [],
  subject: hash,
  authorName: null,
  authoredAtMs: null,
})

const lanes = (row: { lane: number }) => row.lane

const laneOf = (items: ReadonlyArray<{ lane: number }>) => items.map((item) => item.lane)

describe("layoutGraph", () => {
  test("keeps a linear history in one lane", () => {
    const rows = layoutGraph([commit("c", ["b"]), commit("b", ["a"]), commit("a")])

    expect(rows.map(lanes)).toEqual([0, 0, 0])
    expect(rows.every((row) => row.width === 1)).toBe(true)
    expect(rows[0]!.upper).toEqual([])
    expect(laneOf(rows[0]!.lower)).toEqual([0])
    expect(rows[2]!.lower).toEqual([])
  })

  test("opens a lane for a merge's second parent and closes both at their shared ancestor", () => {
    const rows = layoutGraph([
      commit("m", ["a", "b"]),
      commit("a", ["x"]),
      commit("b", ["x"]),
      commit("x"),
    ])

    expect(rows.map(lanes)).toEqual([0, 0, 1, 0])
    expect(laneOf(rows[0]!.branches)).toEqual([1])
    expect(laneOf(rows[0]!.lower)).toEqual([0])
    expect(laneOf(rows[3]!.merges)).toEqual([1])
    expect(laneOf(rows[3]!.upper)).toEqual([0])
    expect(rows.map((row) => row.width)).toEqual([2, 2, 2, 2])
  })

  test("keeps a branch's colour down its lane, across lane moves", () => {
    const rows = layoutGraph([
      { ...commit("m", ["a", "b"]), refs: [{ name: "main", kind: "branch" }] },
      commit("a", ["r"]),
      { ...commit("b", ["r"]), refs: [{ name: "topic", kind: "branch" }] },
      commit("r"),
    ])

    // The topic lane keeps its own colour, and the merge into `r` draws it in that same colour.
    const topic = rows[2]!
    const merge = rows[3]!.merges.find((item) => item.lane === 1)

    expect(rows[1]!.color).toBe(rows[0]!.color)
    expect(merge?.color).toBe(topic.color)
    expect(rows[3]!.upper.find((item) => item.lane === 0)?.color).toBe(rows[0]!.color)
  })

  test("does not repaint a running lane when an intermediate commit carries another branch", () => {
    const rows = layoutGraph([
      { ...commit("b", ["a"]), refs: [{ name: "origin/fix", kind: "remote" }] },
      { ...commit("a", ["r"]), refs: [{ name: "main", kind: "branch" }] },
      commit("r"),
    ])

    expect(rows[0]!.color).toBe(rows[1]!.color)
    expect(rows[1]!.color).toBe(rows[2]!.color)
    expect(rows[1]!.lower[0]?.color).toBe(rows[0]!.color)
  })

  test("draws the default branch's lane in the primary colour, local or remote", () => {
    const rows = layoutGraph(
      [
        { ...commit("b", ["a"]), refs: [{ name: "origin/main", kind: "remote" }] },
        { ...commit("a"), refs: [{ name: "topic", kind: "branch" }] },
      ],
      "main",
    )

    expect(rows[0]!.color).toBe(PRIMARY_COLOR)
    expect(rows[1]!.color).toBe(PRIMARY_COLOR)
    expect(rows[0]!.lower[0]?.color).toBe(PRIMARY_COLOR)
  })

  test("keeps the default branch's colour at a tip shared with the checked-out branch", () => {
    const rows = layoutGraph(
      [
        {
          ...commit("t", ["a"]),
          refs: [
            { name: "HEAD", kind: "head" },
            { name: "topic", kind: "branch" },
            { name: "dev", kind: "branch" },
          ],
        },
        commit("a"),
      ],
      "dev",
    )

    expect(rows[0]!.color).toBe(PRIMARY_COLOR)
    expect(rows[1]!.color).toBe(PRIMARY_COLOR)
  })

  test("turns the lane blue at the default branch's tip, even when a branch ahead of it started it", () => {
    const rows = layoutGraph(
      [
        { ...commit("b", ["a"]), refs: [{ name: "origin/topic", kind: "remote" }] },
        { ...commit("a", ["r"]), refs: [{ name: "dev", kind: "branch" }] },
        commit("r"),
      ],
      "dev",
    )

    expect(rows[1]!.color).toBe(PRIMARY_COLOR)
    expect(rows[2]!.color).toBe(PRIMARY_COLOR)
    // The segment above the default branch tip still belongs to the branch that started the lane.
    expect(rows[1]!.upper[0]?.color).not.toBe(PRIMARY_COLOR)
  })

  test("names a lane from a remote branch when its tip has no local branch", () => {
    const rows = layoutGraph([
      { ...commit("b", ["a"]), refs: [{ name: "origin/feature", kind: "remote" }] },
      commit("a"),
    ])

    expect(rows[0]!.color).toBe(rows[1]!.color)
  })

  test("reuses a lane freed by a finished branch", () => {
    const rows = layoutGraph([
      commit("m", ["a", "b"]),
      commit("b"),
      commit("a", ["p", "q"]),
      commit("p"),
      commit("q"),
    ])

    // `b` frees lane 1, and `a`'s second parent takes that lane back.
    expect(rows[1]!.lane).toBe(1)
    expect(laneOf(rows[2]!.branches)).toEqual([1])
    expect(laneOf(rows[2]!.lower)).toEqual([0])
  })
})

import { describe, expect, test } from "bun:test"
import path from "path"
import { embed, parse } from "../src/highlights"

describe("highlights", () => {
  test("parses the v2.0.27 release notes", async () => {
    const changelog = await Bun.file(path.resolve(import.meta.dir, "../../../CHANGELOG.md")).text()
    const notes = changelog.split(/^## v2\.0\.27 .*$/m)[1].split(/^## /m)[0]
    const result = parse(notes)

    expect(result.problems).toEqual([])
    expect(result.items.map((item) => item.title)).toEqual([
      "Built-In Worktree Tools",
      "Safer Remote Pairing",
      "Installable Web App",
      "Clear Session Failures",
      "Automatic Project Cleanup",
    ])
    expect(result.items[0].body).toBe(
      "Ask OpenCode to use `worktree_create`, `worktree_list`, and `worktree_remove` in Code Mode. You can create " +
        "isolated worktrees, move sessions into them, and remove them with normal edit approval.",
    )
    expect(result.items[2].body).toBe(
      "Use Chrome or Edge’s Install button to install the OpenCode web app, including when it runs behind an " +
        "authenticating proxy.",
    )
    expect(result.items.some((item) => item.body.includes("github.com") || item.body.includes("(["))).toBe(false)
  })

  test("omits desktop shortcuts and quotes from the v2.2.5 TUI build", async () => {
    const changelog = await Bun.file(path.resolve(import.meta.dir, "../../../CHANGELOG.md")).text()
    const notes = changelog.split(/^## v2\.2\.5 .*$/m)[1].split(/^## /m)[0]
    const all = parse(notes).items

    expect(all.map((item) => item.title)).toEqual([
      "Worktree and Shell Mode Shortcuts",
      "Send Quotes From the Comment Popup",
      "Percentage Compaction Buffer",
    ])
    expect(embed(notes)).toBe(JSON.stringify([all[2]]))
  })

  const link = (id: number) => `[#${id}](https://github.com/anomalyco/opencode/pull/${id})`
  const tabs = (sources: string, extra = "") =>
    `### Highlights\n- **Tabs**: Restore tabs. (${sources})${extra}\n### Desktop\n- Tabs. (${sources})`

  test("keeps shared, mixed and unknown sources before limiting TUI highlights", () => {
    const notes = [
      "### Highlights",
      `- **Desktop**: Popup. (${link(1)})`,
      `- **Terminal**: Prompt. (${link(2)})`,
      `- **Shared**: Both clients. (${link(3)})`,
      `- **Mixed**: Two changes. (${link(1)}, ${link(2)})`,
      `- **Unknown**: Missing details. (${link(1)}, ${link(4)})`,
      "- **Unlinked**: No sources.",
      "- **Extra**: Beyond the limit.",
      "### TUI",
      `- Prompt. (${link(2)})`,
      "- Both clients. ([#3](https://github.com/anomalyco/opencode/issues/3))",
      "### Desktop",
      "#### Improvements",
      `- See ${link(4)} for context. (${link(1)}, ${link(3)})`,
      "```md",
      "### Core",
      `- Example only. (${link(1)})`,
      "```",
      "## Previous release",
      "### TUI",
      `- Older change. (${link(1)})`,
    ].join("\r\n")

    const result = parse(notes, "tui")
    expect(result.items.map((item) => item.title)).toEqual(["Terminal", "Shared", "Mixed", "Unknown", "Unlinked"])
    expect(result.problems).toEqual(["Kept the first 5 of 6 highlights"])
  })

  test.each(["Core", "TUI"])("keeps a shared source wrapped in %s", (section) => {
    const notes = `${tabs(link(1))}\n### ${section}\n* Wrapped sources. (${link(2)},\n  ${link(1)})`
    expect(parse(notes, "tui")).toEqual({ items: [{ title: "Tabs", body: "Restore tabs." }], problems: [] })
  })

  test("warns only about the malformed bullet when valid highlights are desktop-only", () => {
    expect(parse(tabs(link(1), "\n- Invalid."), "tui")).toEqual({
      items: [],
      problems: ["Skipped a highlight without a bold title and description: Invalid."],
    })
  })

  test("a desktop-only release needs neither a TUI dialog nor a format warning", () => {
    const notes = tabs(`${link(1)}, ${link(2)}`)
    expect(parse(notes, "tui")).toEqual({ items: [], problems: [] })
    expect(embed(notes)).toBeUndefined()
  })

  test("joins wrapped lines and drops multiple trailing links", () => {
    const result = parse(
      [
        "### Highlights",
        "",
        "- **Reopen Closed Tabs:** Right-click the new-session button to bring back a session you closed by",
        "  mistake. ([#123](https://github.com/anomalyco/opencode/pull/123), [#124](https://github.com/anomalyco/opencode/pull/124))",
        "* **Faster [Search](https://example.com)**: Results now stream in.",
        "",
        "### Core",
        "",
        "- **Not a Highlight**: Ignored.",
      ].join("\n"),
    )

    expect(result).toEqual({
      items: [
        {
          title: "Reopen Closed Tabs",
          body: "Right-click the new-session button to bring back a session you closed by mistake.",
        },
        { title: "Faster Search", body: "Results now stream in." },
      ],
      problems: [],
    })
  })

  test("returns nothing without a Highlights section", () => {
    expect(parse("### Core\n\n- Fixed a bug.")).toEqual({ items: [], problems: [] })
  })

  test("reports malformed highlights instead of failing", () => {
    const result = parse("### Highlights\n\n- Plain bullet without a title.\n")
    expect(result.items).toEqual([])
    expect(result.problems).toHaveLength(2)
  })

  test("limits the number and length of highlights", () => {
    const result = parse(
      [
        "### Highlights",
        ...Array.from({ length: 7 }, (_, index) => `- **Item ${index}**: ${"word ".repeat(100)}`),
      ].join("\n"),
    )

    expect(result.items).toHaveLength(5)
    expect(result.items[0].body.length).toBeLessThanOrEqual(300)
    expect(result.items[0].body.endsWith("…")).toBe(true)
    expect(result.problems).toEqual(["Kept the first 5 of 7 highlights"])
  })
})

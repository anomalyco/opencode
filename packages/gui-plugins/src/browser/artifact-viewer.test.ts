import { describe, expect, test } from "bun:test"
import type { ArtifactInfo } from "@opencode/client/promise"
import { viewedArtifact } from "./artifact-viewer"

const artifact = (id: string, url: string): ArtifactInfo => ({
  id,
  url,
  title: id,
  provider: "console",
  entry: "index.html",
  time: { created: 1, updated: 1 },
})

const server = "http://127.0.0.1:4096"

const report = artifact("art_report", "https://opencode.ai/wrk_1/artifacts/q3-report")

const site = artifact("art_site", "https://cf.example.test/art_site/index.html")

const notes = artifact("art_notes", "/api/experimental/artifacts/art_notes/view/index.html")

const all = [report, site, notes]

describe("viewed artifact", () => {
  test("finds a web artifact at its page or a page under it, and nothing beside it", () => {
    expect(viewedArtifact("https://opencode.ai/wrk_1/artifacts/q3-report", all, server)).toBe(report)
    expect(viewedArtifact("https://opencode.ai/wrk_1/artifacts/q3-report/charts?rev=2#p99", all, server)).toBe(report)
    expect(viewedArtifact("https://opencode.ai/wrk_1/artifacts/q3-report-old", all, server)).toBeUndefined()
    expect(viewedArtifact("https://opencode.ai/wrk_1/artifacts", all, server)).toBeUndefined()
    expect(viewedArtifact("https://evil.example/wrk_1/artifacts/q3-report", all, server)).toBeUndefined()
  })

  test("treats an entry file's folder as the artifact", () => {
    expect(viewedArtifact("https://cf.example.test/art_site/index.html", all, server)).toBe(site)
    expect(viewedArtifact("https://cf.example.test/art_site/about.html", all, server)).toBe(site)
    expect(viewedArtifact("https://cf.example.test/art_other/index.html", all, server)).toBeUndefined()
  })

  test("finds a local artifact by its id as the pane shows it", () => {
    expect(viewedArtifact("artifact://art_notes/index.html", all, server)).toBe(notes)
    expect(viewedArtifact("artifact://art_other/index.html", all, server)).toBeUndefined()
    expect(viewedArtifact("not a url", all, server)).toBeUndefined()
  })
})

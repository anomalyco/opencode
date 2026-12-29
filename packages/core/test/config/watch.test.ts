import path from "path"
import { describe, expect, test } from "bun:test"
import type { ConfigDiscovery } from "@opencode/core/config/discovery"
import { ConfigWatch } from "@opencode/core/config/watch"
import { AbsolutePath } from "@opencode/core/schema"
import { FSUtil } from "@opencode/util/fs-util"

const project = path.resolve("watch-plan-project")
const root = AbsolutePath.make(path.join(project, ".opencode"))
const sources: ConfigDiscovery.Sources = {
  direct: ["opencode.json", "opencode.jsonc"].map((name) => AbsolutePath.make(path.join(project, name))),
  project: [{ path: root, present: false }],
  claude: [AbsolutePath.make(path.join(project, ".claude"))],
  agents: [AbsolutePath.make(path.join(project, ".agents"))],
}

describe("ConfigWatch.plan", () => {
  test("groups missing candidates and keeps parent watches when roots appear", () => {
    const missing = ConfigWatch.plan(sources)
    expect(Array.from(missing.values())).toEqual([
      { path: project, type: "entries", names: [".agents", ".claude", ".opencode", "opencode.json", "opencode.jsonc"] },
    ])
    const system = AbsolutePath.make(path.join(project, "system-opencode"))
    const present = ConfigWatch.plan({
      ...sources,
      system: { path: system, present: true },
      project: [{ path: root, present: true }],
    })
    expect(Array.from(present.values())).toEqual([
      { path: system, type: "directory", ignore: FSUtil.ignoreGlobs },
      { path: root, type: "directory", ignore: FSUtil.ignoreGlobs },
      {
        path: project,
        type: "entries",
        names: [".agents", ".claude", ".opencode", "opencode.json", "opencode.jsonc", "system-opencode"],
      },
    ])
  })

  test("adds exact watches for explicit files only when not already covered", () => {
    expect(ConfigWatch.plan({ ...sources, explicit: sources.direct[0] })).toEqual(ConfigWatch.plan(sources))
    const present = { ...sources, project: [{ path: root, present: true }] }
    expect(ConfigWatch.plan({ ...present, explicit: AbsolutePath.make(path.join(root, "custom.json")) })).toEqual(
      ConfigWatch.plan(present),
    )
    const directory = path.resolve("watch-plan-external")
    expect(
      Array.from(
        ConfigWatch.plan({ ...sources, explicit: AbsolutePath.make(path.join(directory, "custom.json")) }).values(),
      ),
    ).toContainEqual({ path: directory, type: "entries", names: ["custom.json"] })
  })

  test("watches the parent of an external symlink target", () => {
    const global = AbsolutePath.make(path.resolve("watch-plan-global"))
    const dotfiles = path.resolve("watch-plan-dotfiles")
    const present = { ...sources, global }
    expect(ConfigWatch.plan(present, [path.join(global, "shared.json")])).toEqual(ConfigWatch.plan(present))
    expect(Array.from(ConfigWatch.plan(present, [path.join(dotfiles, "opencode.json")]).values())).toContainEqual({
      path: dotfiles,
      type: "entries",
      names: ["opencode.json"],
    })
  })

  test("skips entries watches on filesystem roots", () => {
    const driveRoot = path.parse(project).root
    const rootSources: ConfigDiscovery.Sources = {
      direct: ["opencode.json", "opencode.jsonc"].flatMap((name) => [
        AbsolutePath.make(path.join(driveRoot, name)),
        AbsolutePath.make(path.join(project, name)),
      ]),
      project: [
        { path: AbsolutePath.make(path.join(driveRoot, ".opencode")), present: false },
        { path: root, present: false },
      ],
      claude: [AbsolutePath.make(path.join(driveRoot, ".claude")), AbsolutePath.make(path.join(project, ".claude"))],
      agents: [AbsolutePath.make(path.join(driveRoot, ".agents")), AbsolutePath.make(path.join(project, ".agents"))],
      explicit: AbsolutePath.make(path.join(driveRoot, "custom.json")),
    }
    expect(Array.from(ConfigWatch.plan(rootSources, [path.join(driveRoot, "linked.json")]).values())).toEqual([
      {
        path: project,
        type: "entries",
        names: [".agents", ".claude", ".opencode", "opencode.json", "opencode.jsonc"],
      },
    ])
  })
})

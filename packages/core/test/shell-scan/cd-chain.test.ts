import { describe, expect, test } from "bun:test"
import { Effect } from "effect"
import path from "path"
import { ShellParse } from "@opencode/core/shell/parse"

const scan = (
  command: string,
  shell = "/bin/bash",
  cwd = "/workspace",
  options?: { home?: string | null; path?: path.PlatformPath },
) => Effect.runPromise(ShellParse.scan(command, shell, cwd, options))

describe("ShellParse chained directory changes", () => {
  test("resolves a relative cd after an earlier cd against the running directory", async () => {
    const command = "cd /tmp/oc-repro/project/layer-a && grep -n x app/pages/index.vue; cd ../backend && git status"
    expect(await scan(command, "/bin/bash", "/tmp/oc-repro/project")).toEqual({
      commands: [
        { resource: "grep -n x app/pages/index.vue", save: "grep *" },
        { resource: "git status", save: "git status *" },
      ],
      directories: ["/tmp/oc-repro/project/layer-a", "backend"],
    })
  })

  test.each([
    ["cd src && cd .. && git status", ["src", "."]],
    ['cd "src dir"; cd escaped\\ space', ["src dir", "src dir/escaped space"]],
    ["cd a && cd b && cd ../c", ["a", "a/b", "a/c"]],
    ["cd a\ncd ../b", ["a", "b"]],
    ["cd /outside && cd ../sibling", ["/outside", "../sibling"]],
  ])("rebases sequential directories relative to the invocation cwd: %j", async (command, directories) => {
    const result = await scan(command)
    expect(result.directories).toEqual(directories)
  })

  test("does not change a single relative cd", async () => {
    expect(await scan("cd ../outside && git status")).toEqual({
      commands: [{ resource: "git status", save: "git status *" }],
      directories: ["../outside"],
    })
  })

  test("tracks cd - using the previous directory, and ignores it when previous is unknown", async () => {
    expect((await scan("cd /first && cd - && cd b")).directories).toEqual(["/first", "b"])
    expect((await scan("cd a && cd b && cd - && cd c")).directories).toEqual(["a", "a/b", "a/c"])
    expect((await scan("cd - && cd b")).directories).toEqual(["b"])
  })

  test("tracks chained relative cd inside a subshell or command substitution without moving the parent", async () => {
    expect((await scan("(cd a && cd ../b); cd c")).directories).toEqual(["a", "b", "c"])
    expect((await scan("echo $(cd a && cd ../b); cd c")).directories).toEqual(["a", "b", "c"])
    expect((await scan("cd a && (cd b && cd ../c) && cd ../d")).directories).toEqual(["a", "a/b", "a/c", "d"])
    expect((await scan("cd a && echo $(cd b && cd ../c) && cd ../d")).directories).toEqual(["a", "a/b", "a/c", "d"])
  })

  test("tracks a brace group in the parent shell", async () => {
    expect((await scan("cd a && { cd b && cd ../c; } && cd ../d")).directories).toEqual(["a", "a/b", "a/c", "a/d"])
  })

  test("keeps pipelines, conditional lists, and background commands conservative", async () => {
    expect((await scan("cd a | cat; cd ../b")).directories).toEqual(["a", "../b"])
    expect((await scan("cd a || cd b; cd c")).directories).toEqual(["a", "b", "c"])
    expect((await scan("cd a && cd b || cd c")).directories).toEqual(["a", "b", "c"])
    expect((await scan("cd a & cd b")).directories).toEqual(["a", "b"])
  })

  test("leaves unknown dynamic targets at the last known directory", async () => {
    expect((await scan("cd $TARGET && cd ../sibling")).directories).toEqual(["../sibling"])
    expect((await scan("cd a && cd $TARGET && cd sibling")).directories).toEqual(["a", "a/sibling"])
  })

  test("tracks pushd and popd stack changes", async () => {
    expect((await scan("pushd a && cd b && popd && cd c")).directories).toEqual(["a", "a/b", "c"])
    expect((await scan("pushd a && popd +0 && cd b")).directories).toEqual(["a", "b"])
    expect((await scan("pushd a && pushd b && pushd && cd ../c")).directories).toEqual(["a", "a/b", "c"])
    expect((await scan("cd sub && pushd -n /tmp && cd sibling && popd && cd next")).directories).toEqual([
      "sub",
      "/tmp",
      "sub/sibling",
      "../tmp/next",
    ])
  })

  test("keeps remote tilde targets unresolved without corrupting following directories", async () => {
    expect(
      (await scan("cd ~/src && cd next", "/bin/bash", "/workspace", { home: null, path: path.posix })).directories,
    ).toEqual(["~/src", "next"])
  })
})

import { describe, expect } from "bun:test"
import { $ } from "bun"
import fs from "fs/promises"
import path from "path"
import { Effect, Exit } from "effect"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Git } from "@opencode/core/git"
import { AbsolutePath, RelativePath } from "@opencode/core/schema"
import { VcsPatch } from "@opencode/core/vcs/patch"
import { branch, commit, initGit, initRepo, read, withRemote } from "./fixture/git"
import { tmpdirScoped } from "./fixture/tmpdir"
import { withEnv } from "./fixture/env"
import { testEffect } from "./lib/effect"

const it = testEffect(LayerNode.compile(Git.node))

// The tree of the store's own index, read with Git itself rather than through the service.
const indexTree = (repository: Git.Repository) =>
  Effect.promise(() =>
    $`git --git-dir ${repository.gitDirectory} --work-tree ${repository.worktree} write-tree`
      .env({ ...process.env, GIT_INDEX_FILE: path.join(repository.gitDirectory, "index") })
      .quiet()
      .text(),
  ).pipe(Effect.map((tree) => Git.TreeID.make(tree.trim())))

describe("Git", () => {
  it.live("discovers repository metadata without a work tree", () =>
    Effect.gen(function* () {
      const root = yield* tmpdirScoped()
      yield* Effect.promise(async () => {
        await initRepo(root.path)
        await $`git config core.bare true`.cwd(root.path).quiet()
      })
      const directory = AbsolutePath.make(yield* Effect.promise(() => fs.realpath(root.path)))
      const git = yield* Git.Service
      const repository = yield* git.repo.discover(directory)

      expect(repository?.worktree).toBe(directory)
      expect(repository?.gitDirectory).toBe(AbsolutePath.make(path.join(directory, ".git")))
      expect(repository?.commonDirectory).toBe(repository?.gitDirectory)
    }),
  )

  it.live("clones a remote and reads checkout metadata", () =>
    withRemote((fixture) =>
      Effect.gen(function* () {
        const git = yield* Git.Service
        const target = AbsolutePath.make(path.join(fixture.root, "checkout"))
        const repository = yield* git.repo.clone({ remote: fixture.remote, directory: target })

        expect(yield* git.remote.get(repository)).toBe(fixture.remote)
        expect(yield* git.history.head(repository)).toBeString()
        expect(yield* git.history.branch(repository)).toBe("main")
        expect(yield* git.history.defaultRemoteBranch(repository)).toBe("main")
        expect(repository.worktree).toBe(target)
        expect(repository.gitDirectory).toBe(AbsolutePath.make(path.join(target, ".git")))
        expect(repository.commonDirectory).toBe(repository.gitDirectory)
        expect(yield* read(path.join(target, "README.md"))).toBe("one\n")
      }),
    ),
  )

  it.live("fetches, checks out, and resets remote changes", () =>
    withRemote((fixture) =>
      Effect.gen(function* () {
        const git = yield* Git.Service
        const target = AbsolutePath.make(path.join(fixture.root, "checkout"))
        const repository = yield* git.repo.clone({ remote: fixture.remote, directory: target })

        yield* Effect.promise(() => commit(fixture.source, "two\n", "second"))
        yield* git.sync.fetchRemotes(repository)
        yield* git.sync.resetHard(repository, "origin/main")
        expect(yield* read(path.join(target, "README.md"))).toBe("two\n")

        yield* Effect.promise(() => branch(fixture.source, "feature/docs", "feature\n"))
        yield* git.sync.fetchBranch(repository, { branch: "feature/docs" })
        yield* git.sync.checkoutRemoteBranch(repository, { branch: "feature/docs" })
        yield* git.sync.resetHard(repository, "origin/feature/docs")
        expect(yield* git.history.branch(repository)).toBe("feature/docs")
        expect(yield* read(path.join(target, "README.md"))).toBe("feature\n")
      }),
    ),
  )
})

describe("Git worktrees", () => {
  it.live("creates, lists, and removes linked worktrees", () =>
    Effect.gen(function* () {
      const root = yield* tmpdirScoped()
      yield* Effect.promise(() => initRepo(root.path))
      const directory = AbsolutePath.make(yield* Effect.promise(() => fs.realpath(root.path)))
      const worktree = AbsolutePath.make(`${root.path}-git-worktree`)
      yield* Effect.addFinalizer(() => Effect.promise(() => fs.rm(worktree, { recursive: true, force: true })))
      const git = yield* Git.Service
      const repo = yield* git.repo.discover(directory)
      if (!repo) throw new Error("Repository not found")

      yield* git.worktree.create({ repository: repo, directory: worktree })

      expect((yield* git.worktree.list(repo)).some((entry) => entry.directory.endsWith("-git-worktree"))).toBe(true)
      const linked = yield* git.repo.discover(worktree)
      expect(linked?.worktree).toBe(AbsolutePath.make(yield* Effect.promise(() => fs.realpath(worktree))))
      expect(linked?.commonDirectory).toBe(repo.commonDirectory)
      expect(linked?.gitDirectory).not.toBe(repo.gitDirectory)
      if (!linked) throw new Error("Linked worktree not found")
      yield* git.worktree.remove({ repository: linked, directory: worktree, force: false })
      expect((yield* git.worktree.list(repo)).some((entry) => entry.directory.endsWith("-git-worktree"))).toBe(false)
    }),
  )

  it.live("reads no remote and no root commits from an unborn repository", () =>
    Effect.gen(function* () {
      const root = yield* tmpdirScoped()
      yield* Effect.promise(() => initGit(root.path))
      const git = yield* Git.Service
      const repo = yield* git.repo.discover(AbsolutePath.make(root.path))
      if (!repo) throw new Error("Repository not found")
      expect(yield* git.remote.get(repo)).toBeUndefined()
      expect(yield* git.history.rootCommits(repo)).toEqual([])
    }),
  )

  it.live("fingerprint changes with repository metadata, including from a linked worktree", () =>
    Effect.gen(function* () {
      const root = yield* tmpdirScoped()
      const main = path.join(root.path, "main")
      const linked = path.join(root.path, "linked")
      yield* Effect.promise(() => initGit(main))
      const git = yield* Git.Service
      const fingerprint = (dir: string) => git.repo.fingerprint(AbsolutePath.make(path.join(dir, ".git")))

      expect(yield* fingerprint(root.path)).toBeUndefined()
      const unborn = yield* fingerprint(main)
      expect(unborn).toBeDefined()
      expect(yield* fingerprint(main)).toBe(unborn)

      yield* Effect.promise(() => $`git commit --allow-empty -qm root`.cwd(main).quiet())
      const committed = yield* fingerprint(main)
      expect(committed).not.toBe(unborn)

      yield* Effect.promise(() => $`git worktree add -q ${linked}`.cwd(main).quiet())
      const before = yield* fingerprint(linked)
      expect(before).toBeDefined()
      yield* Effect.promise(() => $`git remote add origin git@github.com:owner/repo.git`.cwd(main).quiet())
      expect(yield* fingerprint(main)).not.toBe(committed)
      expect(yield* fingerprint(linked)).not.toBe(before)
    }),
  )
})

describe("Git trees", () => {
  ;[0, 128].forEach((exitCode) => {
    it.live(`capture handles check-ignore exit ${exitCode}`, () =>
      Effect.gen(function* () {
        const root = yield* tmpdirScoped()
        const project = path.join(root.path, "project")
        const paths = ["scope/allowed.txt", "scope/ignored name.txt"].map((file) => RelativePath.make(file))
        yield* Effect.promise(async () => {
          await fs.mkdir(path.join(project, "scope"), { recursive: true })
          await initRepo(project)
          await Promise.all(paths.map((file) => Bun.write(path.join(project, file), "one\n")))
          await $`git add .`.cwd(project).quiet()
          await $`git commit -m initial`.cwd(project).quiet()
        })
        const git = yield* Git.Service
        const source = yield* git.repo.discover(AbsolutePath.make(project))
        if (!source) throw new Error("Repository not found")
        const repository = yield* git.repo.create({
          worktree: source.worktree,
          gitDirectory: AbsolutePath.make(path.join(root.path, "storage")),
          seed: source,
        })
        const before = yield* indexTree(repository)
        yield* Effect.promise(async () => {
          await Promise.all(paths.map((file) => Bun.write(path.join(project, file), "two\n")))
          await Bun.write(path.join(source.gitDirectory, "info", "exclude"), exitCode === 0 ? `${paths[1]}\n` : "")
          if (exitCode === 128) await Bun.write(path.join(source.gitDirectory, "config"), "[broken\n")
          // A broken config makes git exit before reading stdin, so piping a Buffer races an EPIPE on the writer.
          const stdin = exitCode === 128 ? Bun.file("/dev/null") : Buffer.from(paths.join("\0") + "\0")
          const result =
            await $`git --git-dir ${source.gitDirectory} --work-tree ${source.worktree} check-ignore --no-index --stdin -z < ${stdin}`
              .cwd(project)
              .quiet()
              .nothrow()
          expect(result.exitCode).toBe(exitCode)
        })
        const capture = git.tree.capture({ repository, scopes: [RelativePath.make("scope")], ignores: source })
        if (exitCode === 128) {
          const error = yield* capture.pipe(Effect.flip)
          expect(error).toBeInstanceOf(Git.OperationError)
          expect(error.message).toContain("bad config line")
          expect(yield* indexTree(repository)).toBe(before)
          expect(yield* git.tree.capture({ repository, scopes: [RelativePath.make("missing")], ignores: source })).toBe(
            before,
          )
          return
        }
        expect(yield* git.index.ignored({ repository: source, paths })).toEqual(
          new Set(exitCode === 0 ? [paths[1]] : []),
        )
        const after = yield* capture
        expect(yield* indexTree(repository)).toBe(after)
        expect((yield* git.tree.diff({ repository, from: before, to: after })).map((file) => file.status)).toEqual([
          "modified",
          exitCode === 0 ? "deleted" : "modified",
        ])
      }),
    )
  })

  it.live("creates the store with a SHA-256 seed's object format", () =>
    Effect.gen(function* () {
      const root = yield* tmpdirScoped()
      const project = path.join(root.path, "project")
      yield* Effect.promise(async () => {
        await fs.mkdir(project, { recursive: true })
        await initGit(project, "--object-format=sha256")
        await Bun.write(path.join(project, "a.txt"), "one\n")
        await $`git add .`.cwd(project).quiet()
        await $`git commit -m initial`.cwd(project).quiet()
        await $`git repack -a -d --write-midx`.cwd(project).quiet()
      })
      const git = yield* Git.Service
      const source = yield* git.repo.discover(AbsolutePath.make(project))
      if (!source) throw new Error("Repository not found")
      const repository = yield* git.repo.create({
        worktree: source.worktree,
        gitDirectory: AbsolutePath.make(path.join(root.path, "storage")),
        seed: source,
      })
      const format = yield* Effect.promise(() =>
        $`git --git-dir ${repository.gitDirectory} rev-parse --show-object-format`.quiet().text(),
      )
      expect(format.trim()).toBe("sha256")
      const before = yield* git.tree.capture({ repository, scopes: [RelativePath.make(".")], ignores: source })
      yield* Effect.promise(() => Bun.write(path.join(project, "a.txt"), "two\n"))
      const after = yield* git.tree.capture({ repository, scopes: [RelativePath.make(".")], ignores: source })
      expect((yield* git.tree.diff({ repository, from: before, to: after })).map((file) => file.status)).toEqual([
        "modified",
      ])
    }),
  )

  it.live("replaces an existing SHA-1 store for a SHA-256 seed", () =>
    Effect.gen(function* () {
      const root = yield* tmpdirScoped()
      const project = path.join(root.path, "project")
      const storage = path.join(root.path, "storage")
      yield* Effect.promise(async () => {
        await fs.mkdir(project, { recursive: true })
        await initGit(project, "--object-format=sha256")
        await Bun.write(path.join(project, "a.txt"), "one\n")
        await $`git add .`.cwd(project).quiet()
        await $`git commit -m initial`.cwd(project).quiet()
        await $`git repack -a -d --write-midx`.cwd(project).quiet()
        // A store as earlier versions created it: SHA-1, borrowing the project's objects.
        await $`git init --bare -q --object-format=sha1 ${storage}`.quiet()
        await Bun.write(
          path.join(storage, "objects", "info", "alternates"),
          path.join(project, ".git", "objects") + "\n",
        )
      })
      const git = yield* Git.Service
      const source = yield* git.repo.discover(AbsolutePath.make(project))
      if (!source) throw new Error("Repository not found")
      const repository = yield* git.repo.create({
        worktree: source.worktree,
        gitDirectory: AbsolutePath.make(storage),
        seed: source,
      })
      expect(yield* git.repo.objectFormat(repository)).toBe("sha256")
      expect((yield* Effect.promise(() => fs.readdir(root.path))).sort()).toEqual(["project", "storage"])
      const before = yield* git.tree.capture({ repository, scopes: [RelativePath.make(".")], ignores: source })
      yield* Effect.promise(() => Bun.write(path.join(project, "a.txt"), "two\n"))
      const after = yield* git.tree.capture({ repository, scopes: [RelativePath.make(".")], ignores: source })
      expect((yield* git.tree.diff({ repository, from: before, to: after })).map((file) => file.status)).toEqual([
        "modified",
      ])
    }),
  )

  it.live("lists both sides of a rename as separate file changes", () =>
    Effect.gen(function* () {
      const root = yield* tmpdirScoped()
      yield* Effect.promise(async () => {
        await initRepo(root.path)
        await $`git config diff.renames true`.cwd(root.path).quiet()
        await Bun.write(path.join(root.path, "old name.txt"), "Preserve this content.\n")
      })
      const git = yield* Git.Service
      const repository = yield* git.repo.discover(AbsolutePath.make(root.path))
      if (!repository) throw new Error("Repository not found")
      const before = yield* git.tree.capture({ repository, scopes: [RelativePath.make(".")] })
      yield* Effect.promise(() => fs.rename(path.join(root.path, "old name.txt"), path.join(root.path, "new name.txt")))
      const after = yield* git.tree.capture({ repository, scopes: [RelativePath.make(".")] })

      expect(yield* git.tree.files({ repository, from: before, to: after })).toEqual([
        RelativePath.make("new name.txt"),
        RelativePath.make("old name.txt"),
      ])
      expect(
        (yield* git.tree.diff({ repository, from: before, to: after })).map((file) => [file.file, file.status]),
      ).toEqual([
        ["new name.txt", "added"],
        ["old name.txt", "deleted"],
      ])
    }),
  )

  it.live("caps batched tree patches, keeps per-file stats past the cap, and matches non-ASCII names", () =>
    Effect.gen(function* () {
      const root = yield* tmpdirScoped()
      yield* Effect.promise(() => initRepo(root.path))
      const git = yield* Git.Service
      const repository = yield* git.repo.discover(AbsolutePath.make(root.path))
      if (!repository) throw new Error("Repository not found")
      const before = yield* git.tree.capture({ repository, scopes: [RelativePath.make(".")] })
      const patchLimit = 1024
      const lines = Math.ceil(patchLimit / 80) + 10
      yield* Effect.promise(async () => {
        await Bun.write(path.join(root.path, "a-small.txt"), "small\n")
        await Bun.write(path.join(root.path, "b-large.txt"), `${"x".repeat(79)}\n`.repeat(lines))
        await Bun.write(path.join(root.path, "c-binary.bin"), new Uint8Array([0, 1, 2, 3]))
        await Bun.write(path.join(root.path, "a-caf\u00e9.txt"), "caf\u00e9\n")
      })
      const after = yield* git.tree.capture({ repository, scopes: [RelativePath.make(".")] })

      const diffs = yield* git.tree.diff({
        repository,
        from: before,
        to: after,
        context: 0,
        maxTotalPatchBytes: patchLimit,
      })
      expect(diffs.map((item) => [item.file, item.status, item.additions, item.deletions])).toEqual([
        ["a-caf\u00e9.txt", "added", 1, 0],
        ["a-small.txt", "added", 1, 0],
        ["b-large.txt", "added", lines, 0],
        ["c-binary.bin", "added", 0, 0],
      ])
      // Patch headers are not NUL-delimited; a quoted (octal-escaped) header would orphan this chunk.
      expect(diffs[0]?.patch).toContain("+caf\u00e9\n")
      expect(diffs[1]?.patch).toContain("+small\n")
      expect(diffs[2]?.patch).toBe(VcsPatch.emptyPatch("b-large.txt"))
      expect(diffs[3]?.patch).toBe("")
      expect(yield* git.tree.diff({ repository, from: before, to: after, paths: [] })).toEqual([])
    }),
  )

  it.live(
    "diffs a path selection longer than any platform command line",
    () =>
      Effect.gen(function* () {
        const root = yield* tmpdirScoped()
        yield* Effect.promise(async () => {
          await initRepo(root.path)
          await fs.mkdir(path.join(root.path, "dir", "nested"), { recursive: true })
          await Bun.write(path.join(root.path, "changed.txt"), "before\n")
          await Bun.write(path.join(root.path, "removed.txt"), "removed\n")
          await Bun.write(path.join(root.path, "dir", "nested", "file.txt"), "before\n")
        })
        const git = yield* Git.Service
        const repository = yield* git.repo.discover(AbsolutePath.make(root.path))
        if (!repository) throw new Error("Repository not found")
        const before = yield* git.tree.capture({ repository, scopes: [RelativePath.make(".")] })
        yield* Effect.promise(async () => {
          await Bun.write(path.join(root.path, "changed.txt"), "after\n")
          await fs.rm(path.join(root.path, "removed.txt"))
          await Bun.write(path.join(root.path, "dir", "nested", "file.txt"), "after\n")
          await Bun.write(path.join(root.path, "first.txt"), "first\n")
          await Bun.write(path.join(root.path, "last.txt"), "last\n")
          await Bun.write(path.join(root.path, "unselected.txt"), "unselected\n")
        })
        const after = yield* git.tree.capture({ repository, scopes: [RelativePath.make(".")] })
        const missing = Array.from({ length: process.platform === "win32" ? 600 : 25_000 }, (_, index) =>
          RelativePath.make(`missing/${String(index).padStart(6, "0")}/${"x".repeat(80)}.txt`),
        )
        const paths = ["first.txt", "changed.txt", "removed.txt", "dir", ...missing, "last.txt"].map((file) =>
          RelativePath.make(file),
        )

        const diffs = yield* git.tree.diff({ repository, from: before, to: after, paths })
        expect(diffs.map((item) => [item.file, item.status, item.additions, item.deletions])).toEqual([
          ["changed.txt", "modified", 1, 1],
          ["dir/nested/file.txt", "modified", 1, 1],
          ["first.txt", "added", 1, 0],
          ["last.txt", "added", 1, 0],
          ["removed.txt", "deleted", 0, 1],
        ])
        expect(diffs[0]?.patch).toContain("-before\n+after\n")
        expect(diffs[2]?.patch).toContain("+first\n")
        expect(diffs[4]?.patch).toContain("-removed\n")
        expect(yield* indexTree(repository)).toBe(after)
      }),
    { timeout: 60_000 },
  )

  it.live("captures, compares, previews, and restores scoped trees", () =>
    Effect.gen(function* () {
      const root = yield* tmpdirScoped()
      yield* Effect.promise(async () => {
        await initRepo(root.path)
        await fs.mkdir(path.join(root.path, "scope"))
        await fs.writeFile(path.join(root.path, "scope", "tracked.txt"), "one\n")
        await fs.writeFile(path.join(root.path, "outside.txt"), "outside\n")
        await $`git add .`.cwd(root.path).quiet()
        await $`git commit -m initial`.cwd(root.path).quiet()
      })
      const git = yield* Git.Service
      const source = yield* git.repo.discover(AbsolutePath.make(root.path))
      if (!source) throw new Error("Repository not found")
      const storage = AbsolutePath.make(path.join(root.path, ".snapshot storage"))
      const repository = yield* git.repo.create({ worktree: source.worktree, gitDirectory: storage, seed: source })
      yield* Effect.promise(() => $`git --git-dir ${storage} config --add include.path first.gitconfig`.quiet())
      yield* Effect.promise(() => $`git --git-dir ${storage} config --add include.path second.gitconfig`.quiet())
      yield* Effect.promise(() => $`git --git-dir ${storage} config core.autocrlf true`.quiet())
      yield* git.repo.create({ worktree: source.worktree, gitDirectory: storage, seed: source })
      expect(
        yield* Effect.promise(() => $`git --git-dir ${storage} config --local --includes core.autocrlf`.text()),
      ).toBe("false\n")
      expect(
        (yield* Effect.promise(() => fs.readFile(path.join(storage, "config"), "utf8"))).match(/opencode\.gitconfig/g),
      ).toHaveLength(1)
      expect(
        yield* Effect.promise(() => $`git --git-dir ${storage} config --local --get-all include.path`.text()),
      ).toBe("opencode.gitconfig\nfirst.gitconfig\nsecond.gitconfig\n")
      const before = yield* git.tree.capture({ repository, scopes: [RelativePath.make("scope")] })

      yield* Effect.promise(async () => {
        await fs.writeFile(path.join(root.path, "scope", "tracked.txt"), "two\n")
        await fs.writeFile(path.join(root.path, "scope", "added.txt"), "added\n")
        await fs.writeFile(path.join(root.path, "outside.txt"), "changed outside\n")
      })
      const after = yield* git.tree.capture({ repository, scopes: [RelativePath.make("scope")] })

      expect(yield* git.tree.files({ repository, from: before, to: after })).toEqual([
        RelativePath.make("scope/added.txt"),
        RelativePath.make("scope/tracked.txt"),
      ])
      const diffs = yield* git.tree.diff({ repository, from: before, to: after, context: 1 })
      expect(diffs.map((item) => [item.file, item.status])).toEqual([
        [RelativePath.make("scope/added.txt"), "added"],
        [RelativePath.make("scope/tracked.txt"), "modified"],
      ])

      const files = new Map([[RelativePath.make("scope/tracked.txt"), before]])
      yield* git.tree.restore({ repository, files })
      expect(yield* read(path.join(root.path, "scope", "tracked.txt"))).toBe("one\n")
      expect(yield* read(path.join(root.path, "scope", "added.txt"))).toBe("added\n")
      expect(yield* read(path.join(root.path, "outside.txt"))).toBe("changed outside\n")
    }),
  )
})

describe("Git objects", () => {
  it.live(
    "packs loose objects and combines packs without losing or delegating any object",
    () =>
      Effect.gen(function* () {
        const root = yield* tmpdirScoped()
        const project = path.join(root.path, "project")
        yield* Effect.promise(async () => {
          await fs.mkdir(project)
          await initRepo(project)
          await Bun.write(path.join(project, "seed.txt"), "seed\n")
          await $`git add . && git commit -q -m initial`.cwd(project).quiet()
        })
        const git = yield* Git.Service
        const source = yield* git.repo.discover(AbsolutePath.make(project))
        if (!source) throw new Error("Repository not found")
        const repository = yield* git.repo.create({
          worktree: source.worktree,
          gitDirectory: AbsolutePath.make(path.join(root.path, "storage")),
          seed: source,
        })
        const capture = () => git.tree.capture({ repository, scopes: [RelativePath.make(".")], ignores: source })
        const trees = [yield* capture()]
        const looseFiles = 24
        const packBatches = 2
        const limits = { looseObjectLimit: 20, packCountLimit: 3 }
        // Below default thresholds, pack returns without work.
        yield* git.objects.pack(repository)
        // Enough distinct content to cross the loose-object threshold.
        yield* Effect.promise(() =>
          Promise.all(
            Array.from({ length: looseFiles }, (_, index) =>
              Bun.write(path.join(project, `gen/d${index % 4}/f${index}.txt`), `${index}\n`),
            ),
          ),
        )
        trees.push(yield* capture())
        const objects = path.join(repository.gitDirectory, "objects")
        const alternates = path.join(objects, "info", "alternates")
        // Objects stored in the snapshot repository itself, excluding anything borrowed through alternates.
        const everything = () =>
          Effect.promise(async () => {
            const borrowed = await fs.readFile(alternates, "utf8")
            await fs.rm(alternates)
            const listed =
              await $`git --git-dir ${repository.gitDirectory} cat-file --batch-all-objects ${"--batch-check=%(objectname)"}`.text()
            await fs.writeFile(alternates, borrowed)
            return listed.split("\n").filter(Boolean).toSorted()
          })
        const loose = () => Effect.promise(() => looseObjectIDs(objects))
        const before = yield* everything()
        expect((yield* loose()).length).toBeGreaterThan(limits.looseObjectLimit)

        yield* git.objects.pack(repository, limits)
        expect(yield* loose()).toEqual([])
        expect(yield* everything()).toEqual(before)

        for (let batch = 0; batch < packBatches; batch++) {
          yield* Effect.promise(() => Bun.write(path.join(project, `batch-${batch}.txt`), `${batch}\n`))
          trees.push(yield* capture())
          yield* Effect.promise(async () => {
            const list = await looseObjectIDs(objects)
            await $`git --git-dir ${repository.gitDirectory} pack-objects -q ${path.join(objects, "pack", "pack")} < ${Buffer.from(list.join("\n") + "\n")}`.quiet()
            await $`git --git-dir ${repository.gitDirectory} prune-packed`.quiet()
          })
        }
        const packs = () =>
          Effect.promise(async () =>
            (await fs.readdir(path.join(objects, "pack"))).filter((file) => file.endsWith(".pack")),
          )
        expect((yield* packs()).length).toBeGreaterThanOrEqual(limits.packCountLimit)
        const merged = yield* everything()

        yield* git.objects.pack(repository, limits)
        expect((yield* packs()).length).toBe(1)
        expect(yield* everything()).toEqual(merged)

        expect((yield* git.tree.files({ repository, from: trees[0]!, to: trees.at(-1)! })).length).toBe(
          looseFiles + packBatches,
        )
      }),
    { timeout: 60_000 },
  )
})

describe("Git capture", () => {
  it.live("applies both the store's own and the source's ignore rules and never splits the index", () =>
    Effect.gen(function* () {
      const root = yield* tmpdirScoped()
      const project = path.join(root.path, "project")
      yield* Effect.promise(async () => {
        await fs.mkdir(project)
        await initRepo(project)
        await Bun.write(path.join(project, "tracked.bin"), "small\n")
        await $`git add . && git commit -q -m initial`.cwd(project).quiet()
        await Bun.write(path.join(project, ".git", "info", "exclude"), "source-ignored/\n")
      })
      const git = yield* Git.Service
      const source = yield* git.repo.discover(AbsolutePath.make(project))
      if (!source) throw new Error("Repository not found")
      const storage = AbsolutePath.make(path.join(root.path, "storage"))
      const repository = yield* git.repo.create({ worktree: source.worktree, gitDirectory: storage, seed: source })
      yield* Effect.promise(async () => {
        // Rules an init template left in the store keep applying, and a split index would lose entries.
        await Bun.write(path.join(storage, "info", "exclude"), "store-ignored/\n")
        await $`git --git-dir ${storage} config core.splitIndex true`.quiet()
      })
      const capture = () => git.tree.capture({ repository, scopes: [RelativePath.make(".")], ignores: source })
      const before = yield* capture()
      yield* Effect.promise(async () => {
        await Bun.write(path.join(project, "tracked.bin"), "changed\n")
        await Bun.write(path.join(project, "store-ignored", "a.txt"), "a\n")
        await Bun.write(path.join(project, "source-ignored", "b.txt"), "b\n")
        await Bun.write(path.join(project, "kept.txt"), "kept\n")
      })
      const after = yield* capture()
      expect(yield* git.tree.files({ repository, from: before, to: after })).toEqual([
        RelativePath.make("kept.txt"),
        RelativePath.make("tracked.bin"),
      ])
      expect(yield* capture()).toBe(after)
      expect(yield* Effect.promise(() => fs.readFile(path.join(storage, "info", "exclude"), "utf8"))).toStartWith(
        "store-ignored/\n",
      )
    }),
  )

  it.live("queued captures share one capture that still sees changes made before the call", () =>
    Effect.gen(function* () {
      const { root, project, repository, service, capture } = yield* captureSetup
      const before = yield* capture()
      yield* Effect.promise(() => Bun.write(path.join(project, "a.txt"), "changed\n"))
      const trace = path.join(root.path, "trace")
      const trees = yield* withEnv({ GIT_TRACE: trace }, () =>
        Effect.all(Array.from({ length: 4 }, capture), { concurrency: "unbounded" }),
      )
      expect(new Set(trees).size).toBe(1)
      expect(yield* service.tree.files({ repository, from: before, to: trees[0]! })).toEqual([
        RelativePath.make("a.txt"),
      ])
      expect((yield* traced(trace)).filter((command) => command === "ls-files").length).toBeLessThanOrEqual(2)
    }),
  )

  it.live("skips repeat ignore checks for oversized and info/exclude-only untracked files", () =>
    Effect.gen(function* () {
      const { root, project, capture } = yield* captureSetup
      yield* Effect.promise(async () => {
        await Bun.write(path.join(project, ".git", "info", "exclude"), "excluded.txt\n")
        await Bun.write(path.join(project, "excluded.txt"), "x\n")
        await Bun.write(path.join(project, "large.txt"), "too large\n")
      })
      const first = yield* capture({ maximumUntrackedFileBytes: 4 })
      const trace = path.join(root.path, "trace")
      expect(yield* withEnv({ GIT_TRACE: trace }, () => capture({ maximumUntrackedFileBytes: 4 }))).toBe(first)
      expect((yield* traced(trace)).toSorted()).toEqual(["diff-files", "ls-files"])
      const entries = yield* Effect.promise(() =>
        $`git --git-dir ${root.path}/storage ls-tree --name-only ${first}`.text(),
      )
      expect(entries.split("\n").filter(Boolean)).toEqual(["a.txt", "b.txt"])
    }),
  )

  it.live("seeds and rebuilds the store from a source with a split index", () =>
    Effect.gen(function* () {
      const root = yield* tmpdirScoped()
      const project = path.join(root.path, "project")
      yield* Effect.promise(async () => {
        await fs.mkdir(project)
        await initRepo(project)
        await Bun.write(path.join(project, "a.txt"), "one\n")
        await $`git add . && git commit -q -m initial && git update-index --split-index`.cwd(project).quiet()
      })
      const git = yield* Git.Service
      const source = yield* git.repo.discover(AbsolutePath.make(project))
      if (!source) throw new Error("Repository not found")
      const storage = AbsolutePath.make(path.join(root.path, "storage"))
      const repository = yield* git.repo.create({ worktree: source.worktree, gitDirectory: storage, seed: source })
      expect(yield* Effect.promise(() => Bun.file(path.join(storage, "index")).exists())).toBe(true)
      const capture = () => git.tree.capture({ repository, scopes: [RelativePath.make(".")], ignores: source })
      const before = yield* capture()
      yield* Effect.promise(() => Bun.write(path.join(project, "a.txt"), "two\n"))
      const after = yield* capture()
      expect(yield* git.tree.files({ repository, from: before, to: after })).toEqual([RelativePath.make("a.txt")])
      yield* git.tree.restore({ repository, files: new Map([[RelativePath.make("a.txt"), before]]) })
      expect(yield* read(path.join(project, "a.txt"))).toBe("one\n")

      yield* Effect.promise(() => Bun.write(path.join(storage, "index"), "not an index"))
      expect(yield* capture()).toBe(before)
      expect(
        (yield* Effect.promise(() => fs.readdir(storage))).filter((entry) => entry.startsWith("sharedindex.")),
      ).toEqual([])
    }),
  )
  ;["true", "input"].forEach((autocrlf) => {
    it.live(`renormalizes the seeded index and preserves CRLF bytes on restore when core.autocrlf=${autocrlf}`, () =>
      Effect.gen(function* () {
        const root = yield* tmpdirScoped()
        const project = path.join(root.path, "project")
        const runBat = "@echo off\r\necho hello\r\n"
        const delBat = "@echo off\r\necho bye\r\n"
        const otherBat = "@echo off\r\necho other\r\n"
        const bigBat = "@echo off\r\n" + "rem oversized tracked line\r\n".repeat(4)
        // An older mtime avoids Git's racy-clean rehash so a copied index would trust its LF blobs.
        const old = new Date(Date.now() - 10_000)
        yield* Effect.promise(async () => {
          await initGit(project)
          await fs.appendFile(path.join(project, ".git", "config"), `[core]\n\tautocrlf = ${autocrlf}\n`)
          await fs.mkdir(path.join(project, "pkg"))
          await fs.mkdir(path.join(project, "other"))
          await Bun.write(path.join(project, "pkg", "run.bat"), runBat)
          await Bun.write(path.join(project, "pkg", "del.bat"), delBat)
          await Bun.write(path.join(project, "pkg", "big.bat"), bigBat)
          await Bun.write(path.join(project, "pkg", "gone.bat"), "gone\r\n")
          await Bun.write(path.join(project, "other", "keep.bat"), otherBat)
          for (const rel of ["pkg/run.bat", "pkg/del.bat", "pkg/big.bat", "pkg/gone.bat", "other/keep.bat"]) {
            await fs.utimes(path.join(project, rel), old, old)
          }
          await $`git add . && git commit -q -m initial`.cwd(project).quiet()
          // A pre-existing unstaged deletion forces the add -u fallback before renormalizing.
          await fs.rm(path.join(project, "pkg", "gone.bat"))
        })
        const git = yield* Git.Service
        const source = yield* git.repo.discover(AbsolutePath.make(project))
        if (!source) throw new Error("Repository not found")
        const storage = AbsolutePath.make(path.join(root.path, "storage"))
        const repository = yield* git.repo.create({ worktree: source.worktree, gitDirectory: storage, seed: source })
        expect(yield* Effect.promise(() => Bun.file(path.join(storage, "index")).exists())).toBe(true)
        expect(
          yield* Effect.promise(() => Bun.file(path.join(storage, "objects", "info", "alternates")).exists()),
        ).toBe(true)

        // Small maximumUntrackedFileBytes ensures big.bat stays covered as a tracked entry, not skipped as untracked.
        const capture = (scope: string) =>
          git.tree.capture({
            repository,
            scopes: [RelativePath.make(scope)],
            ignores: source,
            maximumUntrackedFileBytes: 16,
          })
        const before = yield* capture("pkg")
        // Interleaved capture of another scope must not make untouched committed files appear added or modified.
        expect(yield* capture("other")).toBe(before)
        // Corrupt the index while worktree mtimes still match the source index to cover rebuildIndex too.
        yield* Effect.promise(() => Bun.write(path.join(storage, "index"), "not an index"))
        const rebuilt = yield* capture("pkg")
        expect(rebuilt).toBe(before)

        yield* Effect.promise(async () => {
          await Bun.write(path.join(project, "pkg", "run.bat"), "@echo off\r\necho changed\r\n")
          await Bun.write(path.join(project, "pkg", "big.bat"), "tiny\r\n")
          await fs.rm(path.join(project, "pkg", "del.bat"))
        })
        yield* git.tree.restore({
          repository,
          files: new Map([
            [RelativePath.make("pkg/run.bat"), rebuilt],
            [RelativePath.make("pkg/big.bat"), rebuilt],
            [RelativePath.make("pkg/del.bat"), rebuilt],
          ]),
        })
        expect(yield* Effect.promise(() => fs.readFile(path.join(project, "pkg", "run.bat"), "utf8"))).toBe(runBat)
        expect(yield* Effect.promise(() => fs.readFile(path.join(project, "pkg", "big.bat"), "utf8"))).toBe(bigBat)
        expect(yield* Effect.promise(() => fs.readFile(path.join(project, "pkg", "del.bat"), "utf8"))).toBe(delBat)
      }),
    )
  })
})

const captureSetup = Effect.gen(function* () {
  const root = yield* tmpdirScoped()
  const project = path.join(root.path, "project")
  yield* Effect.promise(async () => {
    await fs.mkdir(project)
    await initRepo(project)
    await Bun.write(path.join(project, "a.txt"), "a\n")
    await Bun.write(path.join(project, "b.txt"), "b\n")
    await $`git add . && git commit -q -m initial`.cwd(project).quiet()
  })
  const service = yield* Git.Service
  const source = yield* service.repo.discover(AbsolutePath.make(project))
  if (!source) throw new Error("Repository not found")
  const repository = yield* service.repo.create({
    worktree: source.worktree,
    gitDirectory: AbsolutePath.make(path.join(root.path, "storage")),
    seed: source,
  })
  const capture = (options?: { maximumUntrackedFileBytes?: number }) =>
    service.tree.capture({ repository, scopes: [RelativePath.make(".")], ignores: source, ...options })
  return { root, project, repository, service, capture }
})

const traced = (file: string) =>
  Effect.promise(async () =>
    (await Bun.file(file).text()).split("\n").flatMap((line) => line.match(/trace: built-in: git (\S+)/)?.[1] ?? []),
  )

describe("Git capture recovery", () => {
  const setup = Effect.gen(function* () {
    const root = yield* tmpdirScoped()
    const project = path.join(root.path, "project")
    yield* Effect.promise(async () => {
      await fs.mkdir(project)
      await initRepo(project)
      await Bun.write(path.join(project, "a.txt"), "a\n")
      await Bun.write(path.join(project, "b.txt"), "b\n")
      await $`git add . && git commit -q -m initial`.cwd(project).quiet()
    })
    const git = yield* Git.Service
    const source = yield* git.repo.discover(AbsolutePath.make(project))
    if (!source) throw new Error("Repository not found")
    const repository = yield* git.repo.create({
      worktree: source.worktree,
      gitDirectory: AbsolutePath.make(path.join(root.path, "storage")),
      seed: source,
    })
    const capture = () => git.tree.capture({ repository, scopes: [RelativePath.make(".")], ignores: source })
    return { root, project, repository, capture }
  })

  it.live("sweeps abandoned temporary indexes by their creation time, not their mtime", () =>
    Effect.gen(function* () {
      const { repository, capture } = yield* setup
      const twoHoursAgo = Date.now() - 2 * 60 * 60 * 1000
      const live = path.join(repository.gitDirectory, `index.opencode-${Date.now()}-1-live`)
      const abandoned = path.join(repository.gitDirectory, `index.opencode-${twoHoursAgo}-1-abandoned`)
      yield* Effect.promise(async () => {
        await Bun.write(live, "")
        await Bun.write(abandoned, "")
        // A hard link to an index nobody wrote for hours carries that old mtime while in use.
        await fs.utimes(live, new Date(twoHoursAgo), new Date(twoHoursAgo))
      })
      yield* capture()
      expect(yield* Effect.promise(() => Bun.file(live).exists())).toBe(true)
      expect(yield* Effect.promise(() => Bun.file(abandoned).exists())).toBe(false)
    }),
  )

  it.live("records a tracked file replaced by an embedded repository as a gitlink", () =>
    Effect.gen(function* () {
      const { project, repository, capture } = yield* setup
      yield* capture()
      yield* Effect.promise(async () => {
        await fs.rm(path.join(project, "a.txt"))
        await Bun.write(path.join(project, "a.txt", "inner.txt"), "inner\n")
        await initRepo(path.join(project, "a.txt"))
        await $`git add . && git commit -q -m inner`.cwd(path.join(project, "a.txt")).quiet()
      })
      const tree = yield* capture()
      const entry = yield* Effect.promise(() =>
        $`git --git-dir ${repository.gitDirectory} ls-tree ${tree} a.txt`.text(),
      )
      expect(entry).toStartWith("160000 commit ")
    }),
  )

  it.live("keeps the index when Git cannot even start", () =>
    Effect.gen(function* () {
      const { root, project, repository, capture } = yield* setup
      const before = yield* capture()
      const moved = path.join(root.path, "moved")
      yield* Effect.promise(() => fs.rename(project, moved))
      expect(Exit.isFailure(yield* capture().pipe(Effect.exit))).toBe(true)
      yield* Effect.promise(() => fs.rename(moved, project))
      expect(yield* Effect.promise(() => Bun.file(path.join(repository.gitDirectory, "index")).exists())).toBe(true)
      expect(yield* capture()).toBe(before)
    }),
  )
})

async function looseObjectIDs(objects: string) {
  const prefixes = (await fs.readdir(objects)).filter((entry) => /^[0-9a-f]{2}$/.test(entry))
  const listed = await Promise.all(
    prefixes.map(async (prefix) => (await fs.readdir(path.join(objects, prefix))).map((entry) => prefix + entry)),
  )
  return listed.flat()
}

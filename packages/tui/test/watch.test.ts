import { expect, test } from "bun:test"
import { mkdir, mkdtemp, realpath, rm, symlink, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { fileWatchDirs, watchFile } from "../src/util/watch"

async function waitFor(check: () => boolean) {
  for (let i = 0; i < 100; i++) {
    if (check()) return
    await Bun.sleep(20)
  }
  throw new Error("condition not met")
}

async function root() {
  return realpath(await mkdtemp(path.join(tmpdir(), "tui-watch-")))
}

// Windows needs elevated rights to create file symlinks.
const symlinks = test.skipIf(process.platform === "win32")

symlinks("watches only the file directory when the file is not a symlink or is missing", async () => {
  const dir = await root()
  try {
    const file = path.join(dir, "cli.json")
    expect(fileWatchDirs(file)).toEqual([dir])
    await writeFile(file, "{}")
    expect(fileWatchDirs(file)).toEqual([dir])
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

symlinks("follows a symlink that is created or repointed while watching", async () => {
  const dir = await root()
  try {
    const link = path.join(dir, "config", "cli.json")
    const first = path.join(dir, "one", "cli.json")
    const second = path.join(dir, "two", "cli.json")
    await Bun.write(link, "{}")
    await Bun.write(first, "{}")
    await Bun.write(second, "{}")

    let calls = 0
    const watcher = watchFile(link, () => calls++)
    expect(watcher.dirs()).toEqual([path.dirname(link)])

    // Replace the regular file with a symlink, as a dotfiles manager would.
    await rm(link)
    await symlink(first, link)
    await waitFor(() => watcher.dirs().includes(path.dirname(first)))

    // Repoint the link to a different directory.
    await rm(link)
    await symlink(second, link)
    await waitFor(() => watcher.dirs().includes(path.dirname(second)))
    expect(watcher.dirs()).not.toContain(path.dirname(first))

    const before = calls
    await Bun.sleep(100)
    await writeFile(second, '{"a":1}')
    await waitFor(() => calls > before)
    watcher.close()
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

symlinks("keeps watching the target directory after the target is deleted and recreated", async () => {
  const dir = await root()
  try {
    const target = path.join(dir, "dotfiles", "cli.json")
    const link = path.join(dir, "config", "cli.json")
    await Bun.write(target, "{}")
    await mkdir(path.dirname(link), { recursive: true })
    await symlink(target, link)

    let calls = 0
    const watcher = watchFile(link, () => calls++)
    expect(watcher.dirs()).toContain(path.dirname(target))

    await rm(target)
    await Bun.sleep(300)
    expect(watcher.dirs()).toContain(path.dirname(target))

    const before = calls
    await writeFile(target, '{"a":1}')
    await waitFor(() => calls > before)
    watcher.close()
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

symlinks("watches a target that was missing at startup", async () => {
  const dir = await root()
  try {
    const target = path.join(dir, "dotfiles", "cli.json")
    const link = path.join(dir, "config", "cli.json")
    await mkdir(path.dirname(target), { recursive: true })
    await mkdir(path.dirname(link), { recursive: true })
    await symlink("../dotfiles/cli.json", link)

    let calls = 0
    const watcher = watchFile(link, () => calls++)
    expect(watcher.dirs()).toContain(path.dirname(target))

    await writeFile(target, '{"a":1}')
    await waitFor(() => calls > 0)
    watcher.close()
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

import { expect, test } from "bun:test"
import { realpathSync } from "node:fs"
import { chmod, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { wslSidecarScript } from "./sidecar"

// The sidecar hands this script to `bash -se` on stdin. Running the real script here, against a stand-in for the CLI,
// proves the PATH the server inherits, which `spawnWslSidecar` cannot show without wsl.exe.
const bash = process.platform === "win32" ? undefined : Bun.which("bash")

// The script ends in `exec <opencode> serve`; the stand-in reports the PATH it was handed.
async function fixture(localBin: boolean) {
  const home = realpathSync.native(await mkdtemp(path.join(tmpdir(), "wsl-sidecar-")))
  await writeFile(path.join(home, ".bashrc"), `: > "${path.join(home, "sourced")}"\n`)
  await writeFile(path.join(home, ".profile"), `: > "${path.join(home, "sourced")}"\n`)

  if (localBin) await mkdir(path.join(home, ".local", "bin"), { recursive: true })
  const opencode = path.join(home, "opencode")
  await writeFile(opencode, '#!/bin/sh\nprintf "%s\\n" "$PATH"\n')
  await chmod(opencode, 0o755)

  return { home, opencode }
}

function run(script: string, env: Record<string, string>) {
  return Bun.spawnSync({ cmd: [bash ?? "bash", "-se"], stdin: Buffer.from(script), env })
}

test.skipIf(!bash)("the sidecar drops Windows mounts and adds ~/.local/bin without sourcing startup files", async () => {
  const { home, opencode } = await fixture(true)
  const localBin = path.join(home, ".local", "bin")

  try {
    const result = run(wslSidecarScript({ opencode, packaged: true, port: 1234, password: "secret" }), {
      HOME: home,
      PATH: `/mnt/c/Windows:/usr/bin:/bin`,
    })

    expect(result.stderr.toString()).toBe("")
    expect(result.exitCode).toBe(0)
    expect(result.stdout.toString().trim()).toBe(`${localBin}:/usr/bin:/bin`)
    // `bash -se` is neither a login nor an interactive shell, so neither file runs.
    await expect(Bun.file(path.join(home, "sourced")).exists()).resolves.toBe(false)
  } finally {
    await rm(home, { recursive: true, force: true })
  }
})

test.skipIf(!bash)("an existing ~/.local/bin entry is kept once", async () => {
  const { home, opencode } = await fixture(true)
  const localBin = path.join(home, ".local", "bin")

  try {
    const result = run(wslSidecarScript({ opencode, packaged: false, port: 1234, password: "secret" }), {
      HOME: home,
      PATH: `${localBin}:/usr/bin:/bin`,
    })

    expect(result.exitCode).toBe(0)
    expect(result.stdout.toString().trim()).toBe(`${localBin}:/usr/bin:/bin`)
  } finally {
    await rm(home, { recursive: true, force: true })
  }
})

test.skipIf(!bash)("a home without ~/.local/bin leaves PATH alone", async () => {
  const { home, opencode } = await fixture(false)

  try {
    const result = run(wslSidecarScript({ opencode, packaged: true, port: 1234, password: "secret" }), {
      HOME: home,
      PATH: `/mnt/c/Windows:/usr/bin:/bin`,
    })

    expect(result.exitCode).toBe(0)
    expect(result.stdout.toString().trim()).toBe(`/usr/bin:/bin`)
  } finally {
    await rm(home, { recursive: true, force: true })
  }
})

// `awk` and `sed` are unreachable with an empty PATH, so this runs the `~/.local/bin` line on its own to prove
// `set -euo pipefail` accepts it in the one shape the sidecar can hand it.
test.skipIf(!bash)("the ~/.local/bin line tolerates an empty PATH", async () => {
  const { home } = await fixture(true)
  const script = wslSidecarScript({ opencode: "opencode", packaged: true, port: 1234, password: "secret" })
  const line = script.split("\n").find((entry) => entry.includes("$HOME/.local/bin"))

  try {
    if (!line) throw new Error("the sidecar script no longer adds ~/.local/bin")

    const result = run(`${["set -euo pipefail", line, 'printf "%s\\n" "$PATH"'].join("\n")}`, { HOME: home, PATH: "" })

    expect(result.stderr.toString()).toBe("")
    expect(result.exitCode).toBe(0)
    expect(result.stdout.toString().trim()).toBe(path.join(home, ".local", "bin"))
  } finally {
    await rm(home, { recursive: true, force: true })
  }
})

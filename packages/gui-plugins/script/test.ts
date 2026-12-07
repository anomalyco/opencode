const flags = process.platform === "win32" ? [] : ["--parallel=2", "--no-isolate"]

const result = Bun.spawnSync([process.execPath, "test", ...flags, ...process.argv.slice(2)], {
  stdin: "inherit",
  stdout: "inherit",
  stderr: "inherit",
})

process.exitCode = result.exitCode ?? 1
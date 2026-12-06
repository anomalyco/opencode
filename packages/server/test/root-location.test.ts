import { expect, test } from "bun:test"
import path from "node:path"
import { Global } from "@opencode/util/global"

test("only implicit filesystem root locations fall back to home", () => {
  const directory = process.cwd()
  const child = Bun.spawnSync(
    [
      process.execPath,
      "-e",
      `
        import { requestRef } from ${JSON.stringify(import.meta.resolve("../src/location"))}
        import { HttpServerRequest } from ${JSON.stringify(import.meta.resolve("effect/http"))}
        const url = new URL("http://localhost/api/agent")
        const resolve = () => requestRef(HttpServerRequest.fromWeb(new Request(url))).directory
        const implicit = resolve()
        url.searchParams.set("location[directory]", ${JSON.stringify(directory)})
        console.log(JSON.stringify([implicit, resolve()]))
      `,
    ],
    { cwd: path.parse(directory).root, stdout: "pipe", stderr: "pipe" },
  )
  if (child.exitCode !== 0) throw new Error(child.stderr.toString())
  const [implicit, explicit] = JSON.parse(child.stdout.toString()) as string[]
  expect(implicit).toBe(Global.Path.home)
  expect(explicit).toBe(directory)
})

import { expect, test } from "bun:test"
import path from "node:path"

const cwd = path.resolve(import.meta.dirname, "..")

async function evalConfig(code: string, env: Record<string, string | undefined>) {
  const child = Bun.spawn([process.execPath, "-e", code], {
    cwd,
    env: { ...process.env, ...env },
    stdout: "pipe",
    stderr: "pipe",
  })

  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ])

  return { stdout, stderr, exitCode }
}

const modeCases = [
  { name: "local development", ci: "", build: "", built: false },
  { name: "local production build", ci: "", build: "1", built: true },
  { name: "CI production build", ci: "true", build: "", built: true },
  { name: "CI cannot opt into development", ci: "true", build: "0", built: true },
] as const

const externalFiles = ["./playwright.config.ts", "./e2e/stability/playwright.config.ts"] as const

// Start all 7 independent child evaluations together so CI pays one startup instead of seven.
const pending = Promise.all([
  ...modeCases.map(({ ci, build }) =>
    evalConfig('import config from "./playwright.config.ts"; console.log(JSON.stringify(config))', {
      CI: ci,
      PLAYWRIGHT_BUILD: build,
      PLAYWRIGHT_BASE_URL: undefined,
      PLAYWRIGHT_PORT: "4321",
      PLAYWRIGHT_SERVER_HOST: "127.0.0.2",
      PLAYWRIGHT_SERVER_PORT: "4322",
    }),
  ),
  ...externalFiles.map((file) =>
    evalConfig(
      `import config from ${JSON.stringify(file)}; console.log(JSON.stringify({ ...config, fixtureHost: process.env.PLAYWRIGHT_SERVER_HOST, fixturePort: process.env.PLAYWRIGHT_SERVER_PORT }))`,
      { CI: "true", PLAYWRIGHT_BASE_URL: "http://127.0.0.1:4444" },
    ),
  ),
  evalConfig('import "./playwright.config.ts"', {
    CI: "true",
    PLAYWRIGHT_BASE_URL: "https://e2e.example.com",
  }),
])

test.each(modeCases.map((entry, index) => ({ ...entry, index })))("Playwright uses $name", async ({ built, index }) => {
  const result = (await pending)[index]!

  expect(result.exitCode).toBe(0)
  const config = JSON.parse(result.stdout)
  expect(config.use.baseURL).toBe("http://127.0.0.1:4321")
  expect(config.webServer.url).toBe(config.use.baseURL)
  expect(config.webServer.command).toBe(
    built
      ? "bun run build && bun e2e/utils/serve.ts --host 127.0.0.1 --port 4321"
      : "bun run dev -- --host 127.0.0.1 --port 4321 --strictPort",
  )
  expect(config.webServer.reuseExistingServer).toBe(!built)
  expect(config.webServer.env).toEqual({
    VITE_OPENCODE_TEST_FIXTURES: "1",
    VITE_OPENCODE_SERVER_HOST: built ? "127.0.0.1" : "127.0.0.2",
    VITE_OPENCODE_SERVER_PORT: built ? "4321" : "4322",
  })
})

test.each(externalFiles.map((file, index) => [file, modeCases.length + index] as const))(
  "%s leaves an explicit external app unmanaged",
  async (_file, index) => {
    const result = (await pending)[index]!

    expect(result.exitCode).toBe(0)
    const config = JSON.parse(result.stdout)
    expect(config.webServer).toBeUndefined()
    expect(config.use.baseURL).toBe("http://127.0.0.1:4444")
    expect(config.fixtureHost).toBe("127.0.0.1")
    expect(config.fixturePort).toBe("4444")
  },
)

test("Playwright rejects HTTPS targets unsupported by the API fixtures", async () => {
  const result = (await pending)[modeCases.length + externalFiles.length]!

  expect(result.exitCode).not.toBe(0)
  expect(result.stderr).toContain("E2E fixtures require an http:// app URL")
})
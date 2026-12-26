/** @jsxImportSource @opentui/solid */
import { InputRenderable, TextareaRenderable } from "@opentui/core"
import { ManualClock } from "@opentui/core/testing"
import type { FormFields, LocationRef, ModelInfo } from "@opencode/client"
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { onMount } from "solid-js"
import { DialogIntegration } from "../../../src/component/dialog-integration"
import { ConfigProvider } from "../../../src/config"
import { ClientProvider } from "../../../src/context/client"
import { DataProvider, useData } from "../../../src/context/data"
import { Keymap } from "../../../src/context/keymap"
import { LocationProvider, useLocation } from "../../../src/context/location"
import { ThemeProvider } from "../../../src/context/theme"
import { DialogProvider, useDialog } from "../../../src/ui/dialog"
import { Toast, ToastProvider } from "../../../src/ui/toast"
import { emptyThemeSource } from "../../fixture/fixture"
import { model } from "../../fixture/local"
import { createApi, createEventStream, createFetch, json } from "../../fixture/tui-client"
import { TestTuiContexts } from "../../fixture/tui-environment"
import { createTuiResolvedConfig } from "../../fixture/tui-runtime"

test("renders account management with an uncategorized add row and marks the active credential", async () => {
  const fixture = await renderIntegration()

  try {
    const frame = fixture.app.captureCharFrame()
    const lines = frame.split("\n")

    expect(frame.indexOf("Add account")).toBeLessThan(frame.indexOf("Connected accounts"))
    expect(frame.indexOf("Connected accounts")).toBeLessThan(frame.indexOf("Personal"))
    expect(frame.indexOf("Personal")).toBeLessThan(frame.indexOf("Work"))
    expect(lines.find((line) => line.includes("Personal"))).toContain("\u25cf")
    expect(lines.find((line) => line.includes("Work"))).not.toContain("\u25cf")
    expect(frame).not.toContain("OPENAI_API_KEY")
  } finally {
    fixture.app.renderer.destroy()
  }
})

test("opens the key connection prompt from the initially focused add account row", async () => {
  const fixture = await renderIntegration()

  try {
    fixture.app.mockInput.pressEnter()
    await fixture.app.waitForFrame((frame) => frame.includes("API key") && !frame.includes("Connected accounts"))

    expect(fixture.requests).toEqual([])
  } finally {
    fixture.app.renderer.destroy()
  }
})

test("skips hidden authentication fields and sends their defaults", async () => {
  const fixture = await renderIntegration(undefined, [
    { type: "string", key: "server", title: "Console URL", hidden: true, default: "https://example.com/console" },
    { type: "string", key: "optional", hidden: true },
  ])

  try {
    fixture.app.mockInput.pressEnter()
    await fixture.app.waitFor(() => fixture.app.renderer.currentFocusedEditor instanceof TextareaRenderable)
    expect(fixture.app.captureCharFrame()).not.toContain("Console URL")
    await fixture.app.mockInput.typeText("test-key")
    fixture.app.mockInput.pressEnter()
    await fixture.app.waitFor(() => fixture.requests.length === 1)
    expect(fixture.requests).toEqual([
      {
        method: "POST",
        path: "/api/integration/openai/connect/key",
        body: { key: "test-key", answer: { server: "https://example.com/console" } },
      },
    ])
  } finally {
    fixture.app.renderer.destroy()
  }
})

test("switches the selected account with enter and keeps the reactive account manager open", async () => {
  const fixture = await renderIntegration()

  try {
    fixture.app.mockInput.pressArrow("down")
    fixture.app.mockInput.pressArrow("down")
    fixture.app.mockInput.pressEnter()

    await fixture.app.waitForFrame((frame) => {
      const line = frame.split("\n").find((entry) => entry.includes("Work"))
      return frame.includes("Connected accounts") && line?.includes("\u25cf") === true
    })

    expect(fixture.requests).toEqual([{ method: "POST", path: "/api/credential/cred_work/activate" }])
    expect(fixture.accounts.map((account) => account.id)).toEqual(["cred_work", "cred_personal"])
    const frame = fixture.app.captureCharFrame()
    expect(frame.indexOf("Personal")).toBeLessThan(frame.indexOf("Work"))
    expect(fixture.reads.integration).toBe(1)
    expect(fixture.reads.model).toBeGreaterThan(0)
    expect(fixture.reads.provider).toBeGreaterThan(0)
  } finally {
    fixture.app.renderer.destroy()
  }
})

test("does not refetch when selecting the already-active account", async () => {
  const fixture = await renderIntegration()

  try {
    fixture.app.mockInput.pressArrow("down")
    fixture.app.mockInput.pressEnter()

    expect(fixture.requests).toEqual([])
    expect(fixture.reads.model).toBe(0)
    expect(fixture.reads.provider).toBe(0)
  } finally {
    fixture.app.renderer.destroy()
  }
})

test("renames the selected account through a prefilled prompt and reopens the account manager", async () => {
  const fixture = await renderIntegration()

  try {
    fixture.app.mockInput.pressArrow("down")
    fixture.app.mockInput.pressArrow("down")
    fixture.app.mockInput.pressKey("r", { ctrl: true })
    await fixture.app.waitFor(() => fixture.app.renderer.currentFocusedEditor instanceof TextareaRenderable)

    const textarea = fixture.app.renderer.currentFocusedEditor
    if (!(textarea instanceof TextareaRenderable)) throw new Error("expected focused rename prompt")
    expect(textarea.plainText).toBe("Work")

    await fixture.app.mockInput.typeText(" Account")
    fixture.app.mockInput.pressEnter()
    await fixture.app.waitForFrame((frame) => frame.includes("Connected accounts") && frame.includes("Work Account"))

    expect(fixture.requests).toEqual([
      { method: "PATCH", path: "/api/credential/cred_work", body: { label: "Work Account" } },
    ])
    expect(fixture.accounts.find((account) => account.id === "cred_work")?.label).toBe("Work Account")
  } finally {
    fixture.app.renderer.destroy()
  }
})

test("requires delete confirmation and preserves the account manager when another credential remains", async () => {
  const fixture = await renderIntegration()

  try {
    fixture.app.mockInput.pressArrow("down")
    fixture.app.mockInput.pressArrow("down")
    fixture.app.mockInput.pressKey("d", { ctrl: true })

    expect(fixture.requests).toEqual([])

    fixture.app.mockInput.pressKey("d", { ctrl: true })
    await fixture.app.waitForFrame((frame) => frame.includes("Connected accounts") && !frame.includes("Work"))

    expect(fixture.requests).toEqual([{ method: "DELETE", path: "/api/credential/cred_work" }])
    expect(fixture.accounts).toEqual([{ type: "credential", method: "key", id: "cred_personal", label: "Personal" }])
    expect(fixture.reads.model).toBe(0)
    expect(fixture.reads.provider).toBe(0)
    expect(fixture.app.captureCharFrame()).toContain("Add account")
    expect(fixture.app.captureCharFrame()).toContain("Personal")
  } finally {
    fixture.app.renderer.destroy()
  }
})

const acme: Account = {
  type: "credential",
  method: "oauth",
  id: "cred_acme",
  label: "alice@acme.test · Acme SSO",
  experimental: { identity: "Acme SSO" },
}

test("offers neither another account nor a rename for an identity's sign-in", async () => {
  const fixture = await renderIntegration(undefined, undefined, [acme])

  try {
    const frame = fixture.app.captureCharFrame()
    expect(frame).not.toContain("Add account")
    expect(frame).toContain("alice@acme.test · Acme SSO")
    expect(frame).toContain("delete")
    expect(frame).not.toContain("rename")

    fixture.app.mockInput.pressKey("r", { ctrl: true })
    await fixture.app.renderOnce()
    expect(fixture.app.captureCharFrame()).not.toContain("Rename account")
    expect(fixture.requests).toEqual([])
  } finally {
    fixture.app.renderer.destroy()
  }
})

test("says that removing an identity's shared sign-in signs out everywhere", async () => {
  const fixture = await renderIntegration(undefined, undefined, [acme])

  try {
    fixture.app.mockInput.pressKey("d", { ctrl: true })
    await fixture.app.waitForFrame((frame) => frame.includes("again to sign out of Acme SSO"))
    expect(fixture.requests).toEqual([])

    fixture.app.mockInput.pressKey("d", { ctrl: true })
    await fixture.app.waitForFrame((frame) => frame.includes("Signed out of Acme SSO everywhere"))
    expect(fixture.requests).toEqual([{ method: "DELETE", path: "/api/credential/cred_acme" }])
  } finally {
    fixture.app.renderer.destroy()
  }
})

test("renames the account label rather than its delete-confirmation message", async () => {
  const fixture = await renderIntegration()

  try {
    fixture.app.mockInput.pressArrow("down")
    fixture.app.mockInput.pressArrow("down")
    fixture.app.mockInput.pressKey("d", { ctrl: true })
    await fixture.app.waitForFrame((frame) => frame.includes("again to confirm"))

    fixture.app.mockInput.pressKey("r", { ctrl: true })
    await fixture.app.waitFor(() => fixture.app.renderer.currentFocusedEditor instanceof TextareaRenderable)

    const textarea = fixture.app.renderer.currentFocusedEditor
    if (!(textarea instanceof TextareaRenderable)) throw new Error("expected focused rename prompt")
    expect(textarea.plainText).toBe("Work")
  } finally {
    fixture.app.renderer.destroy()
  }
})

test("marks the remaining account active after deleting the active credential", async () => {
  const fixture = await renderIntegration()

  try {
    fixture.app.mockInput.pressArrow("down")
    fixture.app.mockInput.pressKey("d", { ctrl: true })
    fixture.app.mockInput.pressKey("d", { ctrl: true })

    await fixture.app.waitForFrame((frame) => {
      const line = frame.split("\n").find((entry) => entry.includes("Work"))
      return !frame.includes("Personal") && line?.includes("\u25cf") === true
    })

    expect(fixture.requests).toEqual([{ method: "DELETE", path: "/api/credential/cred_personal" }])
    expect(fixture.accounts).toEqual([{ type: "credential", method: "key", id: "cred_work", label: "Work" }])
  } finally {
    fixture.app.renderer.destroy()
  }
})

test("hides account rename and delete actions while the add account row is selected", async () => {
  const fixture = await renderIntegration()

  try {
    expect(fixture.app.captureCharFrame()).not.toContain("rename")
    expect(fixture.app.captureCharFrame()).not.toContain("delete")

    fixture.app.mockInput.pressKey("r", { ctrl: true })
    fixture.app.mockInput.pressKey("d", { ctrl: true })
    fixture.app.mockInput.pressKey("d", { ctrl: true })

    expect(fixture.requests).toEqual([])
    expect(fixture.app.renderer.currentFocusedEditor).toBeInstanceOf(InputRenderable)
    expect(fixture.app.captureCharFrame()).toContain("Connected accounts")

    fixture.app.mockInput.pressArrow("down")
    await fixture.app.waitForFrame((frame) => frame.includes("rename") && frame.includes("delete"))

    fixture.app.mockInput.pressArrow("up")
    await fixture.app.waitForFrame((frame) => !frame.includes("rename") && !frame.includes("delete"))
  } finally {
    fixture.app.renderer.destroy()
  }
})

test("uses the active location for integration data without scoping credential requests", async () => {
  const location = { directory: "/remote/project" }
  const fixture = await renderIntegration(location)

  try {
    fixture.app.mockInput.pressArrow("down")
    fixture.app.mockInput.pressArrow("down")
    fixture.app.mockInput.pressEnter()

    await fixture.app.waitFor(() => fixture.requests.length === 1)
    expect(fixture.locations).toContainEqual(location)
    expect(fixture.locations.at(-1)).toEqual(location)
    expect(fixture.credentialQueries).toEqual([""])
  } finally {
    fixture.app.renderer.destroy()
  }
})

test("leaves MCP integrations out of the connect menu", async () => {
  await using fixture = await renderMenu()
  await fixture.app.waitForFrame((frame) => frame.includes("OpenAI"))

  const frame = fixture.app.captureCharFrame()
  expect(frame).not.toContain("Linear")
  expect(frame).not.toContain("MCP")
})

test("still offers an MCP integration when the MCP dialog asks for it", async () => {
  await using fixture = await renderMenu("linear")
  await fixture.app.waitForFrame((frame) => frame.includes("Linear"))

  expect(fixture.app.captureCharFrame()).not.toContain("OpenAI")
})

test("search matches integrations by ID as well as name", async () => {
  await using fixture = await renderMenu()
  await fixture.app.waitForFrame(
    (frame) => frame.includes("OpenAI") && fixture.app.renderer.currentFocusedRenderable instanceof InputRenderable,
  )

  await fixture.app.mockInput.typeText("google")
  await fixture.app.waitForFrame((frame) => !frame.includes("OpenAI"))
  const frame = fixture.app.captureCharFrame()
  expect(frame).toContain("Gemini API key")
  expect(frame).toContain("Google AI Ultra plan")
})

test.each(["agy", "anti", "antigravity"])("search matches Google AI Ultra plan for %s", async (query) => {
  await using fixture = await renderMenu()
  await fixture.app.waitForFrame(
    (frame) => frame.includes("OpenAI") && fixture.app.renderer.currentFocusedRenderable instanceof InputRenderable,
  )

  await fixture.app.mockInput.typeText(query)
  const frame = await fixture.app.waitForFrame((frame) => !frame.includes("OpenAI"))
  expect(frame).toContain("Google AI Ultra plan")
  expect(frame).not.toContain("Gemini API key")
})

test("search for gemini lists Gemini API key before Google AI Ultra plan", async () => {
  await using fixture = await renderMenu()
  await fixture.app.waitForFrame(
    (frame) => frame.includes("OpenAI") && fixture.app.renderer.currentFocusedRenderable instanceof InputRenderable,
  )

  await fixture.app.mockInput.typeText("gemini")
  const frame = await fixture.app.waitForFrame((frame) => !frame.includes("OpenAI"))
  expect(frame).toMatch(/Gemini API key[\s\S]*Google AI Ultra plan/)
})

test("lists Claude Agent's account and sign-in under Anthropic", async () => {
  await using fixture = await renderMenu()
  await fixture.app.waitForFrame(
    (frame) => frame.includes("Anthropic") && fixture.app.renderer.currentFocusedRenderable instanceof InputRenderable,
  )
  expect(
    fixture.app
      .captureCharFrame()
      .split("\n")
      .filter((line) => line.includes("Claude Agent") && !line.includes("Anthropic")),
  ).toEqual([])

  // Searching for the plan finds the row it is listed under.
  await fixture.app.mockInput.typeText("claude")
  await fixture.app.waitForFrame((frame) => !frame.includes("OpenAI"))
  fixture.app.mockInput.pressEnter()
  const accounts = await fixture.app.waitForFrame((frame) => frame.includes("Connected accounts"))
  expect(accounts.split("\n").find((line) => line.includes("Claude Agent"))).toContain("\u25cf")

  fixture.app.mockInput.pressEnter()
  const methods = await fixture.app.waitForFrame((frame) => frame.includes("Connect Anthropic"))
  expect(methods).toMatch(/Claude Agent[\s\S]*API key/)
})

test("asks for a sign-in an integration reports it needs before it has any connection", async () => {
  await using fixture = await renderMenu()
  await fixture.app.waitForFrame(
    (frame) => frame.includes("LiteLLM") && fixture.app.renderer.currentFocusedRenderable instanceof InputRenderable,
  )

  await fixture.app.mockInput.typeText("litellm")
  const frame = await fixture.app.waitForFrame((frame) => !frame.includes("OpenAI"))
  expect(frame).toContain("Sign in required →")
  expect(frame).not.toContain("✓")
})

async function renderMenu(integrationID?: string) {
  const calls = createFetch(async (url, request) => {
    if (url.pathname !== "/api/integration") return undefined
    const directory = decodeURIComponent(request.headers.get("x-opencode-directory") ?? process.cwd())
    return json({
      location: { directory, project: { id: "proj_test", directory, canonical: directory } },
      data: [
        { id: "openai", name: "OpenAI", methods: [{ type: "key", label: "API key" }], connections: [] },
        { id: "anthropic", name: "Anthropic", methods: [{ type: "key", label: "API key" }], connections: [] },
        {
          id: "litellm",
          name: "LiteLLM",
          methods: [{ type: "oauth", id: "identity:acme", label: "Sign in with Acme SSO" }],
          connections: [],
          experimental: { status: { status: "needs_auth", message: "Sign in with Acme SSO" } },
        },
        {
          id: "claude-agent",
          name: "Claude Agent",
          methods: [{ type: "external", id: "claude-login", label: "Claude Agent" }],
          connections: [{ type: "credential", id: "cred_claude", label: "Claude Agent", method: "external" }],
        },
        { id: "google", name: "Gemini API key", methods: [{ type: "key", label: "Gemini API key" }], connections: [] },
        {
          id: "google-ai-plan",
          name: "Google AI Ultra plan",
          methods: [{ type: "oauth", id: "google", label: "Sign in with Google (AI Ultra)" }],
          connections: [],
        },
        {
          id: "linear",
          name: "Linear",
          methods: [{ type: "oauth", id: "mcp", label: "Sign in" }],
          connections: [],
          metadata: { source: "mcp" },
        },
      ],
    })
  })

  function Probe() {
    const data = useData()
    const dialog = useDialog()
    onMount(() => {
      void data.location.integration
        .sync()
        .then(() => dialog.replace(() => <DialogIntegration integrationID={integrationID} />))
    })
    return null
  }

  const app = await testRender(
    () => (
      <TestTuiContexts>
        <ConfigProvider config={createTuiResolvedConfig()}>
          <Keymap.Provider>
            <ToastProvider>
              <ClientProvider api={createApi(calls.fetch)}>
                <DataProvider directory={process.cwd()}>
                  <LocationProvider>
                    <ThemeProvider mode="dark" source={emptyThemeSource}>
                      <DialogProvider>
                        <Probe />
                      </DialogProvider>
                    </ThemeProvider>
                  </LocationProvider>
                </DataProvider>
              </ClientProvider>
            </ToastProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 100, height: 30, kittyKeyboard: true, targetFps: 60 },
  )
  app.renderer.start()

  return {
    app,
    [Symbol.asyncDispose]: async () => app.renderer.destroy(),
  }
}

type Account = {
  readonly type: "credential"
  readonly method: "key" | "oauth"
  readonly id: string
  readonly label: string
  readonly experimental?: { readonly identity?: string }
}

async function renderIntegration(activeLocation?: LocationRef, form?: FormFields, initial?: Account[]) {
  const events = createEventStream()
  const requests: Array<{ method: string; path: string; body?: unknown }> = []
  const locations: LocationRef[] = []
  const credentialQueries: string[] = []
  const reads = { integration: 0, model: 0, provider: 0 }
  let accounts: Account[] = initial ?? [
    { type: "credential", method: "key", id: "cred_personal", label: "Personal" },
    { type: "credential", method: "key", id: "cred_work", label: "Work" },
  ]

  const calls = createFetch(async (url, request) => {
    const directory =
      url.searchParams.get("location[directory]") ??
      decodeURIComponent(request.headers.get("x-opencode-directory") ?? process.cwd())
    const requestedLocation = { directory }
    const location = {
      ...requestedLocation,
      project: { id: "proj_test", directory, canonical: directory },
    }

    if (url.pathname === "/api/integration") {
      locations.push(requestedLocation)
      reads.integration++
      return json({
        location,
        data: [
          {
            id: "openai",
            name: "OpenAI",
            methods: [{ type: "key", label: "API key", form }],
            connections: [...accounts, { type: "env", name: "OPENAI_API_KEY" }],
          },
        ],
      })
    }

    if (request.method === "POST" && url.pathname === "/api/integration/openai/connect/key") {
      requests.push({ method: request.method, path: url.pathname, body: await request.json() })
      return new Response(null, { status: 204 })
    }

    if (url.pathname === "/api/model") {
      reads.model++
      return json({ location, data: [] })
    }

    if (url.pathname === "/api/provider") {
      reads.provider++
      return json({ location, data: [] })
    }

    if (request.method === "POST" && /^\/api\/credential\/[^/]+\/activate$/.test(url.pathname)) {
      credentialQueries.push(url.search)
      const id = url.pathname.split("/")[3]
      const active = accounts.find((account) => account.id === id)
      if (!active) throw new Error(`unknown credential: ${id}`)
      accounts = [active, ...accounts.filter((account) => account.id !== id)]
      requests.push({ method: request.method, path: url.pathname })
      events.emit({
        id: `evt_switched_${id}`,
        created: Date.now(),
        type: "credential.switched",
        data: { integrationID: "openai", credentialID: id },
      })
      return new Response(null, { status: 204 })
    }

    if (request.method === "PATCH" && /^\/api\/credential\/[^/]+$/.test(url.pathname)) {
      const id = url.pathname.split("/")[3]
      const body = (await request.json()) as { label: string }
      accounts = accounts.map((account) => (account.id === id ? { ...account, label: body.label } : account))
      requests.push({ method: request.method, path: url.pathname, body })
      events.emit({
        id: `evt_updated_${id}`,
        created: Date.now(),
        type: "credential.updated",
        data: { integrationID: "openai", credentialID: id },
      })
      return new Response(null, { status: 204 })
    }

    if (request.method === "DELETE" && /^\/api\/credential\/[^/]+$/.test(url.pathname)) {
      const id = url.pathname.split("/")[3]
      const active = accounts[0]?.id === id
      accounts = accounts.filter((account) => account.id !== id)
      requests.push({ method: request.method, path: url.pathname })
      events.emit({
        id: `evt_deleted_${id}`,
        created: Date.now(),
        type: "credential.updated",
        data: { integrationID: "openai", credentialID: id },
      })
      if (active)
        events.emit({
          id: `evt_switched_${id}`,
          created: Date.now(),
          type: "credential.switched",
          data: { integrationID: "openai", credentialID: accounts[0]?.id ?? null },
        })
      return new Response(null, { status: 204 })
    }

    return undefined
  }, events)

  function Probe() {
    const data = useData()
    const dialog = useDialog()
    const location = useLocation()
    onMount(() => {
      location.set(activeLocation)
      void data.location.integration
        .sync(activeLocation)
        .then(() => dialog.replace(() => <DialogIntegration integrationID="openai" autoConnect />))
    })
    return null
  }

  const app = await testRender(
    () => (
      <TestTuiContexts>
        <ConfigProvider config={createTuiResolvedConfig()}>
          <Keymap.Provider>
            <ToastProvider>
              <ClientProvider api={createApi(calls.fetch)}>
                <DataProvider directory={process.cwd()}>
                  <LocationProvider>
                    <ThemeProvider mode="dark" source={emptyThemeSource}>
                      <DialogProvider>
                        <Probe />
                      </DialogProvider>
                      <Toast />
                    </ThemeProvider>
                  </LocationProvider>
                </DataProvider>
              </ClientProvider>
            </ToastProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 100, height: 30, kittyKeyboard: true, targetFps: 60 },
  )

  app.renderer.start()
  // An identity's sign-in leaves nothing to add.
  const adds = !accounts.some((account) => account.experimental?.identity)
  await app.waitForFrame(
    (frame) => frame.includes("Add account") === adds && accounts.every((account) => frame.includes(account.label)),
  )
  await app.waitFor(() => app.renderer.currentFocusedEditor instanceof InputRenderable)

  return {
    app,
    reads,
    requests,
    locations,
    credentialQueries,
    get accounts() {
      return accounts
    },
  }
}

test("leaves a blank row between the OAuth title and its instructions under new designs", async () => {
  await using fixture = await renderOAuth({ paste: true, newDesigns: true })
  const frame = await fixture.app.waitForFrame((frame) => frame.includes("Redirect URL"))
  const lines = frame.split("\n")
  const title = lines.findIndex((line) => line.includes("opensend") && line.includes("esc"))

  expect(lines[title + 1]?.trim()).toBe("")
  expect(lines[title + 2]).toContain("Authorize opensend in your browser.")
})

test("keeps the OAuth paste prompt layout without new designs", async () => {
  await using fixture = await renderOAuth({ paste: true, newDesigns: false })
  const frame = await fixture.app.waitForFrame((frame) => frame.includes("Redirect URL"))
  const lines = frame.split("\n")
  const title = lines.findIndex((line) => line.includes("opensend") && line.includes("esc"))

  expect(lines[title + 1]?.trim()).toBe("")
  expect(lines[title + 2]).toContain("Authorize opensend in your browser.")
  expect(frame.split("Authorize opensend in your browser.").length).toBe(2)
})

test("says who signed in when the new connection has a label of its own", async () => {
  await using fixture = await renderOAuth({ newDesigns: true, signIn: "alice@acme.test" })
  await fixture.app.waitForFrame((frame) => frame.includes("Connected opensend as alice@acme.test"))
})

test("keeps the toast to the integration's name when the connection is only labeled after it", async () => {
  await using fixture = await renderOAuth({ newDesigns: true, signIn: "opensend" })
  const frame = await fixture.app.waitForFrame((frame) => frame.includes("Connected opensend"))
  expect(frame).not.toContain("Connected opensend as")
})

/**
 * `signIn` completes the sign-in with a connection under that label. `started` holds the attempt's start, and
 * `status` answers its status checks in place of the default.
 */
async function renderOAuth(input: {
  paste?: true
  newDesigns: boolean
  signIn?: string
  notice?: string
  url?: string
  width?: number
  height?: number
  started?: Promise<void>
  status?: (time: { created: number; expires: number }) => Response | Promise<Response>
}) {
  const time = { created: Date.now(), expires: Date.now() + 60_000 }
  const state = { complete: false }
  const requests: Array<{ method: string; path: string }> = []
  const calls = createFetch(async (url, request) => {
    if (url.pathname.startsWith("/api/integration/opensend/connect/oauth"))
      requests.push({ method: request.method, path: url.pathname })
    const directory = decodeURIComponent(request.headers.get("x-opencode-directory") ?? process.cwd())
    const location = { directory, project: { id: "proj_test", directory, canonical: directory } }
    if (url.pathname === "/api/integration")
      return json({
        location,
        data: [
          {
            id: "opensend",
            name: "opensend",
            methods: [{ type: "oauth", id: "mcp", label: "opensend" }],
            connections:
              state.complete && input.signIn
                ? [{ type: "credential", id: "cred_new", label: input.signIn, method: "oauth" }]
                : [],
            metadata: { source: "mcp" },
          },
        ],
      })
    if (url.pathname === "/api/model" || url.pathname === "/api/provider") return json({ location, data: [] })
    if (request.method === "POST" && url.pathname === "/api/integration/opensend/connect/oauth") {
      await input.started
      return json({
        location,
        data: {
          attemptID: "att_test",
          url: input.url ?? "https://opensend.example.com/api/auth/oauth2/authorize?response_type=code",
          instructions: "Authorize opensend in your browser. This window will close automatically.",
          mode: "auto",
          ...(input.paste ? { paste: true } : {}),
          ...(input.notice ? { notice: input.notice } : {}),
          time,
        },
      })
    }
    if (request.method === "DELETE" && url.pathname === "/api/integration/opensend/connect/oauth/att_test")
      return new Response(null, { status: 204 })
    if (url.pathname === "/api/integration/opensend/connect/oauth/att_test") {
      if (input.status) return input.status(time)
      if (!input.signIn) return json({ location, data: { status: "pending" } })
      state.complete = true
      return json({ location, data: { status: "complete", time } })
    }
    return undefined
  })

  function Probe() {
    const data = useData()
    const dialog = useDialog()
    onMount(() => {
      void data.location.integration
        .sync()
        .then(() => dialog.replace(() => <DialogIntegration integrationID="opensend" autoConnect />))
    })
    return null
  }

  const app = await testRender(
    () => (
      <TestTuiContexts>
        <ConfigProvider config={createTuiResolvedConfig({ experimental: { "new-designs": input.newDesigns } })}>
          <Keymap.Provider>
            <ToastProvider>
              <ClientProvider api={createApi(calls.fetch)}>
                <DataProvider directory={process.cwd()}>
                  <LocationProvider>
                    <ThemeProvider mode="dark" source={emptyThemeSource}>
                      <DialogProvider>
                        <Probe />
                      </DialogProvider>
                      <Toast />
                    </ThemeProvider>
                  </LocationProvider>
                </DataProvider>
              </ClientProvider>
            </ToastProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: input.width ?? 100, height: input.height ?? 30, kittyKeyboard: true, targetFps: 60 },
  )
  app.renderer.start()

  return {
    app,
    requests,
    [Symbol.asyncDispose]: async () => app.renderer.destroy(),
  }
}

const cancelled = { method: "DELETE", path: "/api/integration/opensend/connect/oauth/att_test" }
const statusChecks = (requests: Array<{ method: string; path: string }>) =>
  requests.filter((request) => request.method === "GET").length

async function until(predicate: () => boolean | Promise<boolean>) {
  const deadline = Date.now() + 2_000
  while (!(await predicate())) {
    if (Date.now() > deadline) throw new Error("Timed out waiting for the predicate")
    await Bun.sleep(10)
  }
}

test("cancels the sign-in when its status check fails", async () => {
  await using fixture = await renderOAuth({
    newDesigns: true,
    status: () => json({ _tag: "InternalServerError", message: "Status check failed" }, { status: 500 }),
  })
  await until(() => fixture.requests.some((request) => request.method === "DELETE"))
  const frame = await fixture.app.waitForFrame((frame) => !frame.includes("Waiting for authorization"))

  expect(fixture.requests.filter((request) => request.method === "DELETE")).toEqual([cancelled])
  expect(frame).not.toContain("opensend.example.com")
})

test("keeps waiting for the sign-in while its integration is not loaded", async () => {
  const replies = { notFound: 1 }
  await using fixture = await renderOAuth({
    newDesigns: true,
    signIn: "alice@acme.test",
    status: (time) => {
      if (replies.notFound-- > 0)
        return json(
          { _tag: "IntegrationNotFoundError", integrationID: "opensend", message: "Integration not found: opensend" },
          { status: 404 },
        )
      return json({ location: { directory: process.cwd() }, data: { status: "complete", time } })
    },
  })
  // The second check follows the first after the 500ms poll interval.
  await until(() => statusChecks(fixture.requests) === 2)
  await fixture.app.waitForFrame((frame) => frame.includes("Connected opensend"))

  expect(statusChecks(fixture.requests)).toBe(2)
  expect(fixture.requests.some((request) => request.method === "DELETE")).toBe(false)
})

test("cancels a sign-in that starts after its dialog was closed", async () => {
  const started = Promise.withResolvers<void>()
  await using fixture = await renderOAuth({ newDesigns: true, started: started.promise })
  await fixture.app.waitForFrame((frame) => frame.includes("Starting authorization"))

  fixture.app.mockInput.pressEscape()
  await fixture.app.waitForFrame((frame) => !frame.includes("Starting authorization"))
  started.resolve()
  await until(() => fixture.requests.some((request) => request.method === "DELETE"))

  expect(fixture.requests).toEqual([{ method: "POST", path: "/api/integration/opensend/connect/oauth" }, cancelled])
  expect(fixture.app.captureCharFrame()).not.toContain("Waiting for authorization")
})

test("ignores a status reply that arrives after its dialog was closed", async () => {
  const reply = Promise.withResolvers<Response>()
  const sent = Promise.withResolvers<void>()
  await using fixture = await renderOAuth({
    newDesigns: true,
    status: () => {
      sent.resolve()
      return reply.promise
    },
  })
  await sent.promise
  await fixture.app.waitForFrame((frame) => frame.includes("Waiting for authorization"))

  fixture.app.mockInput.pressEscape()
  await until(() => fixture.requests.some((request) => request.method === "DELETE"))
  reply.resolve(
    json({ location: { directory: process.cwd() }, data: { status: "failed", message: "Late failure", time: {} } }),
  )
  await fixture.app.waitForVisualIdle({ quietFrames: 3 })

  expect(fixture.app.captureCharFrame()).not.toContain("Late failure")
  expect(statusChecks(fixture.requests)).toBe(1)
})

const GOOGLE_NOTICE =
  "Requests on your Google AI Ultra plan follow Google's Unpaid Services Terms: Google logs prompts, code and responses to improve its models, including through human review. https://ai.google.dev/gemini-api/terms#unpaid-services"

// The full notice wraps at spaces; the URL may break after a hyphen, so only its ends are pinned.
function expectFullNotice(frame: string) {
  const text = frame.replace(/\s+/g, " ")
  expect(text).toContain(
    "Requests on your Google AI Ultra plan follow Google's Unpaid Services Terms: Google logs prompts, code and responses to improve its models, including through human review.",
  )
  expect(text).toContain("https://ai.google.dev/gemini")
  expect(text).toContain("terms#unpaid-services")
}

test("wraps the full sign-in notice and keeps the paste prompt whole", async () => {
  for (const newDesigns of [true, false]) {
    for (const size of [
      { width: 100, height: 40 },
      { width: 80, height: 24 },
    ]) {
      await using fixture = await renderOAuth({ paste: true, notice: GOOGLE_NOTICE, newDesigns, ...size })
      const frame = await fixture.app.waitForFrame(
        (frame) => frame.includes("Redirect URL") && frame.includes("Unpaid Services Terms") && /submit/i.test(frame),
      )

      expectFullNotice(frame)
      expect(frame).toContain("https://opensend.example.com/api/auth/oauth2/")
      expect(frame).toContain("Redirect URL")
      // Normal spacing: the title keeps its blank row under it.
      const lines = frame.split("\n")
      const title = lines.findIndex((line) => line.includes("opensend") && line.includes("esc"))
      expect(lines[title + 1]?.trim()).toBe("")
    }
  }
})

test("fits the wrapped notice, url, field and submit at 60x20 with tight spacing", async () => {
  for (const newDesigns of [true, false]) {
    await using fixture = await renderOAuth({
      paste: true,
      notice: GOOGLE_NOTICE,
      newDesigns,
      width: 60,
      height: 20,
    })
    const frame = await fixture.app.waitForFrame(
      (frame) => frame.includes("Redirect URL") && frame.includes("human review") && /submit/i.test(frame),
    )

    expectFullNotice(frame)
    expect(frame).toContain("https://opensend.example.com/api/auth/oauth2/")
    // Tight spacing: the instructions follow the title with no blank row.
    const lines = frame.split("\n")
    const title = lines.findIndex((line) => line.includes("opensend") && line.includes("esc"))
    expect(lines[title + 1]).toContain("Authorize opensend in your browser.")
  }
})

test("needs 19 rows at 60 columns to show the field and submit", async () => {
  await using fits = await renderOAuth({ paste: true, notice: GOOGLE_NOTICE, newDesigns: true, width: 60, height: 19 })
  const frame = await fits.app.waitForFrame((frame) => frame.includes("Redirect URL") && frame.includes("human review"))
  expect(frame).toMatch(/submit/i)

  await using short = await renderOAuth({ paste: true, notice: GOOGLE_NOTICE, newDesigns: true, width: 60, height: 18 })
  const clipped = await short.app.waitForFrame(
    (frame) => frame.includes("Redirect URL") && frame.includes("human review"),
  )
  expect(clipped).not.toMatch(/submit/i)
})

test("shows no notice row for a sign-in without one", async () => {
  for (const size of [
    { width: 100, height: 40 },
    { width: 80, height: 24 },
    { width: 60, height: 20 },
  ]) {
    await using fixture = await renderOAuth({ paste: true, newDesigns: true, ...size })
    const frame = await fixture.app.waitForFrame((frame) => frame.includes("Redirect URL"))
    expect(frame).not.toContain("Unpaid Services Terms")
  }
})

const GOOGLE_URL =
  "https://accounts.google.com/o/oauth2/v2/auth?client_id=680186431664-n77kagmc2shlutibutg718vdv027dpl1.apps.googleusercontent.com&redirect_uri=http%3A%2F%2F127.0.0.1%3A53682%2Foauth2callback&response_type=code&scope=openid+email+profile+https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fgenerative-language.peruserquota&code_challenge=p9FhV2s6wQ4tY7uZ1aB3cD5eF7gH9iJkLmNoPqRsTuVwXyZ0123456789&code_challenge_method=S256&state=v1B2n3M4k5L6j7H8g9F0eDcBa98ZyxWvuTsrQpoNmlKjIh&nonce=a1B2c3D4e5F6g7H8i9J0kLmNoPqRsTuVwXyZ0123456789"

test("caps the long Google authorize link at two rows while the prompt stays whole", async () => {
  for (const newDesigns of [true, false]) {
    for (const size of [
      { width: 100, height: 40 },
      { width: 80, height: 24 },
      { width: 60, height: 20 },
    ]) {
      await using fixture = await renderOAuth({
        paste: true,
        notice: GOOGLE_NOTICE,
        url: GOOGLE_URL,
        newDesigns,
        ...size,
      })
      const frame = await fixture.app.waitForFrame(
        (frame) =>
          frame.includes("https://accounts.google.com") &&
          frame.includes("human review") &&
          frame.includes("Redirect URL") &&
          /submit/i.test(frame),
      )

      expectFullNotice(frame)
      const rows = frame.split("\n")
      const first = rows.findIndex((line) => line.includes("https://accounts.google.com"))
      // The link keeps two rows, and the second carries an ellipsis because the URL is longer.
      expect(rows[first + 1]).toContain("…")
      expect(rows[first + 2]?.trim()).toBe("")
      // Only the two capped rows are drawn; the rest of the URL stays in the copy, open and hyperlink actions.
      expect(frame).not.toContain("nonce=")
      expect(rows[first].trim().length).toBeLessThanOrEqual(54)
      expect(rows[first + 1].trim().length).toBeLessThanOrEqual(54)
      expect(frame).toContain("Redirect URL")
      expect(frame).toMatch(/submit/i)
    }
  }
})

type ClaudeAccount = {
  readonly type: "credential"
  readonly method: "external"
  readonly id: string
  readonly label: string
  readonly status?: { readonly status: "needs_auth"; readonly message: string; readonly url?: string }
}

async function renderClaudeAgent(
  input: {
    newDesigns?: boolean
    accounts?: ClaudeAccount[]
    models?: ModelInfo[]
    width?: number
    height?: number
    clock?: ManualClock
    onIntegrationRead?: (accounts: ClaudeAccount[]) => void
  } = {},
) {
  const directory = process.cwd()
  const location = { directory, project: { id: "proj_test", directory, canonical: directory } }
  const events = createEventStream()
  const requests: Array<{ method: string; path: string; body?: unknown }> = []
  const copied: string[] = []
  const connectedIDs: Array<string | undefined> = []
  let nextID = 1
  let accounts: ClaudeAccount[] = input.accounts ? [...input.accounts] : []
  let models: ModelInfo[] = input.models ? [...input.models] : []
  let eventSeq = 0
  let syncedAfterConnect = 0
  let connectedCount = 0

  const calls = createFetch(async (url, request) => {
    if (url.pathname === "/api/integration") {
      input.onIntegrationRead?.(accounts)
      if (connectedCount > 0) syncedAfterConnect++
      return json({
        location,
        data: [
          { id: "anthropic", name: "Anthropic", methods: [{ type: "key", label: "API key" }], connections: [] },
          {
            id: "claude-agent",
            name: "Claude Agent",
            methods: [{ type: "external", id: "claude-login", label: "Claude Agent" }],
            connections: accounts,
          },
        ],
      })
    }
    if (url.pathname === "/api/model") return json({ location, data: models })
    if (url.pathname === "/api/provider") return json({ location, data: [] })
    if (request.method === "POST" && url.pathname === "/api/integration/claude-agent/connect/external") {
      const body = (await request.json()) as { methodID: string; label?: string }
      requests.push({ method: request.method, path: url.pathname, body })
      const id = `cred_claude_${nextID++}`
      const label = body.label ?? (accounts.length === 0 ? "Claude Agent" : `Claude Agent ${accounts.length + 1}`)
      accounts = [{ type: "credential", method: "external", id, label }, ...accounts]
      connectedCount++
      return new Response(null, { status: 204 })
    }
    if (request.method === "DELETE" && /^\/api\/credential\/[^/]+$/.test(url.pathname)) {
      const id = url.pathname.split("/")[3]
      requests.push({ method: request.method, path: url.pathname })
      accounts = accounts.filter((account) => account.id !== id)
      return new Response(null, { status: 204 })
    }
    return undefined
  }, events)

  function Probe() {
    const data = useData()
    const dialog = useDialog()
    onMount(() => {
      void data.location.integration
        .sync()
        .then(() =>
          dialog.replace(() => (
            <DialogIntegration
              integrationID="anthropic"
              autoConnect
              onConnected={(integrationID) => connectedIDs.push(integrationID)}
            />
          )),
        )
    })
    return null
  }

  const app = await testRender(
    () => (
      <TestTuiContexts
        clipboard={{
          async read() {
            return undefined
          },
          async write(text) {
            copied.push(text)
          },
        }}
      >
        <ConfigProvider
          config={createTuiResolvedConfig({
            animations: false,
            experimental: { "new-designs": input.newDesigns ?? true },
          })}
        >
          <Keymap.Provider>
            <ToastProvider>
              <ClientProvider api={createApi(calls.fetch)}>
                <DataProvider directory={directory}>
                  <LocationProvider>
                    <ThemeProvider mode="dark" source={emptyThemeSource}>
                      <DialogProvider>
                        <Probe />
                      </DialogProvider>
                      <Toast />
                    </ThemeProvider>
                  </LocationProvider>
                </DataProvider>
              </ClientProvider>
            </ToastProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    {
      width: input.width ?? 100,
      height: input.height ?? 30,
      kittyKeyboard: true,
      targetFps: 60,
      ...(input.clock ? { clock: input.clock } : {}),
    },
  )

  if (input.clock) {
    app.renderer.pause()
  }
  if (!input.clock) {
    app.renderer.start()
  }

  const waitForText = async (matches: (frame: string) => boolean) => {
    let last = ""
    await until(async () => {
      if (input.clock) await app.renderOnce()
      last = app.captureCharFrame()
      return matches(last)
    }).catch(() => {
      throw new Error(`Timed out waiting for frame:\n${last}`)
    })
    return last
  }

  const emit = (type: "integration.updated" | "model.updated") => {
    events.emit({
      id: `evt_claude_${++eventSeq}`,
      created: Date.now(),
      type,
      location: { directory },
      data: {},
    })
  }

  return {
    app,
    requests,
    copied,
    connectedIDs,
    waitForText,
    emit,
    get accounts() {
      return accounts
    },
    get syncedAfterConnect() {
      return syncedAfterConnect
    },
    setStatus(status: ClaudeAccount["status"]) {
      const first = accounts[0]
      if (!first) return
      accounts = [{ ...first, ...(status ? { status } : { status: undefined }) }, ...accounts.slice(1)]
    },
    setModels(next: ModelInfo[]) {
      models = next
    },
    [Symbol.asyncDispose]: async () => app.renderer.destroy(),
  }
}

test.each([true, false])("shows the Claude Agent setup step without a link (newDesigns=%s)", async (newDesigns) => {
  await using fixture = await renderClaudeAgent({ newDesigns })
  await fixture.waitForText(
    (frame) =>
      frame.includes("Connect Anthropic") &&
      frame.includes("Claude Agent") &&
      (newDesigns || fixture.app.renderer.currentFocusedRenderable instanceof InputRenderable),
  )

  fixture.app.mockInput.pressEnter()
  const frame = await fixture.waitForText(
    (frame) => frame.includes("Connect Claude Agent") && frame.includes("claude auth login"),
  )

  expect(frame).toContain("Use your Claude plan or another Claude Code login.")
  expect(frame).toContain("Sign-in command")
  expect(frame).toContain("connect enter")
  expect(frame).toContain(newDesigns ? "copy command c" : "copy c")
  expect(frame).not.toContain("code.claude.com")
  expect(frame).not.toContain("https://")
  expect(frame).not.toContain("install guide")
  expect(frame).not.toContain("Connected Claude Agent")
  expect(fixture.requests).toEqual([])
  expect(fixture.connectedIDs).toEqual([])

  fixture.app.mockInput.pressKey("c")
  await fixture.waitForText((frame) => frame.includes("Copied to clipboard"))
  expect(fixture.copied).toEqual(["claude auth login"])
})

test("waits for the Claude Code check and shows missing-binary errors without rendering the URL", async () => {
  await using fixture = await renderClaudeAgent()
  await fixture.waitForText((frame) => frame.includes("Connect Anthropic") && frame.includes("Claude Agent"))
  fixture.app.mockInput.pressEnter()
  await fixture.waitForText((frame) => frame.includes("Connect Claude Agent"))

  fixture.app.mockInput.pressEnter()
  const checking = await fixture.waitForText(
    (frame) => frame.includes("Checking Claude Code") && fixture.syncedAfterConnect >= 1,
  )
  expect(checking).not.toContain("Connected Claude Agent")
  expect(fixture.connectedIDs).toEqual([])
  expect(fixture.requests).toEqual([
    { method: "POST", path: "/api/integration/claude-agent/connect/external", body: { methodID: "claude-login" } },
  ])

  fixture.setStatus({
    status: "needs_auth",
    message: "Claude Code is not installed. Install it, then run `claude auth login`.",
    url: "https://code.claude.com/docs/en/setup",
  })
  fixture.emit("integration.updated")

  const failed = await fixture.waitForText(
    (frame) => frame.includes("Claude Code is not installed.") && frame.includes("check again enter"),
  )
  expect(failed).not.toContain("Checking Claude Code")
  expect(failed).not.toContain("Connected Claude Agent")
  expect(failed).not.toContain("code.claude.com")
  expect(failed).not.toContain("https://")
  expect(fixture.connectedIDs).toEqual([])
})

test.each([
  {
    name: "not installed",
    message: "Claude Code is not installed. Install it, then run `claude auth login`.",
    expected: "Claude Code is not installed.",
    url: "https://code.claude.com/docs/en/setup",
  },
  {
    name: "not logged in",
    message: "Claude Code is not logged in. Run `claude auth login` in a terminal.",
    expected: "Claude Code is not logged in.",
  },
  {
    name: "too old",
    message: "Claude Code 2.1.247 is too old; 2.1.248 or later is required. Run `claude update`.",
    expected: "Claude Code 2.1.247 is too old",
  },
])("opens Claude Agent setup from a Sign in required row when $name", async (scenario) => {
  await using fixture = await renderClaudeAgent({
    accounts: [
      {
        type: "credential",
        method: "external",
        id: "cred_existing",
        label: "Claude Agent",
        status: {
          status: "needs_auth",
          message: scenario.message,
          ...(scenario.url ? { url: scenario.url } : {}),
        },
      },
    ],
  })
  await fixture.waitForText(
    (frame) =>
      frame.includes("Connected accounts") &&
      frame.includes("Sign in required →") &&
      fixture.app.renderer.currentFocusedRenderable instanceof InputRenderable,
  )

  fixture.app.mockInput.pressArrow("down")
  fixture.app.mockInput.pressEnter()
  const frame = await fixture.waitForText(
    (frame) => frame.includes("Connect Claude Agent") && frame.includes(scenario.expected),
  )
  expect(frame).toContain("check again enter")
  expect(frame).not.toContain("code.claude.com")
  expect(frame).not.toContain("https://")
  expect(fixture.requests).toEqual([])
})

test("replaces the old Claude Agent credential with its label and confirms before reporting connected", async () => {
  const haiku: ModelInfo = { ...model("haiku"), providerID: "claude-agent", name: "Claude Haiku 5.5" }
  let failConfirm = false
  await using fixture = await renderClaudeAgent({
    accounts: [
      {
        type: "credential",
        method: "external",
        id: "cred_old",
        label: "Work",
        status: {
          status: "needs_auth",
          message: "Claude Code is not logged in. Run `claude auth login` in a terminal.",
        },
      },
    ],
    onIntegrationRead: (accounts) => {
      if (!failConfirm || !accounts[0]) return
      failConfirm = false
      accounts[0] = {
        ...accounts[0],
        status: {
          status: "needs_auth",
          message: "Claude Code is not logged in. Run `claude auth login` in a terminal.",
        },
      }
    },
  })
  await fixture.waitForText(
    (frame) =>
      frame.includes("Connected accounts") &&
      frame.includes("Work") &&
      fixture.app.renderer.currentFocusedRenderable instanceof InputRenderable,
  )

  fixture.app.mockInput.pressArrow("down")
  fixture.app.mockInput.pressEnter()
  await fixture.waitForText((frame) => frame.includes("Connect Claude Agent"))

  // First retry: models appear, but the confirming integration read reports needs_auth.
  fixture.app.mockInput.pressEnter()
  await fixture.waitForText((frame) => frame.includes("Checking Claude Code") && fixture.syncedAfterConnect >= 1)
  expect(fixture.requests).toEqual([
    {
      method: "POST",
      path: "/api/integration/claude-agent/connect/external",
      body: { methodID: "claude-login", label: "Work" },
    },
    { method: "DELETE", path: "/api/credential/cred_old" },
  ])

  failConfirm = true
  fixture.setModels([haiku])
  fixture.emit("model.updated")
  const rejected = await fixture.waitForText(
    (frame) => frame.includes("Claude Code is not logged in.") && !frame.includes("Checking Claude Code"),
  )
  expect(rejected).not.toContain("Connected Claude Agent")
  expect(fixture.connectedIDs).toEqual([])

  // Second retry: models appear after the probe clears with no status problem.
  fixture.setModels([])
  const before = fixture.syncedAfterConnect
  fixture.app.mockInput.pressEnter()
  await fixture.waitForText((frame) => frame.includes("Checking Claude Code") && fixture.syncedAfterConnect > before)
  expect(fixture.requests.slice(2)).toEqual([
    {
      method: "POST",
      path: "/api/integration/claude-agent/connect/external",
      body: { methodID: "claude-login", label: "Work" },
    },
    { method: "DELETE", path: "/api/credential/cred_claude_1" },
  ])

  fixture.setModels([haiku])
  fixture.emit("model.updated")
  await fixture.waitForText((frame) => frame.includes("Connected Claude Agent as Work"))
  expect(fixture.connectedIDs).toEqual(["claude-agent"])
  expect(fixture.accounts.map((account) => account.label)).toEqual(["Work"])
})

test("times out a stalled Claude Code check and still settles on a late status update", async () => {
  const clock = new ManualClock()
  await using fixture = await renderClaudeAgent({ clock, width: 60, height: 20 })
  await fixture.waitForText((frame) => frame.includes("Connect Anthropic") && frame.includes("Claude Agent"))
  fixture.app.mockInput.pressEnter()
  await fixture.waitForText((frame) => frame.includes("Connect Claude Agent"))

  fixture.app.mockInput.pressEnter()
  await until(async () => {
    await fixture.app.renderOnce()
    return fixture.syncedAfterConnect >= 1 && clock.pendingTimerCount > 0
  })

  clock.advance(65_000)
  const timedOut = await fixture.waitForText((frame) => frame.includes("Couldn't confirm that Claude Code is ready."))
  expect(timedOut).toContain("check again enter")
  expect(timedOut).not.toContain("code.claude.com")
  expect(fixture.connectedIDs).toEqual([])

  fixture.setStatus({
    status: "needs_auth",
    message: "Claude Code is not logged in. Run `claude auth login` in a terminal.",
  })
  fixture.emit("integration.updated")
  const settled = await fixture.waitForText((frame) => frame.includes("Claude Code is not logged in."))
  expect(settled).not.toContain("Couldn't confirm that Claude Code is ready.")
  expect(fixture.connectedIDs).toEqual([])
})

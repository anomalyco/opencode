import type { SessionMessageAssistant } from "@opencode/client/promise"
import { expect, test, type Locator, type Page } from "@playwright/test"
import {
  NO_PROVIDER,
  SERVER,
  T0,
  draftHref,
  expectPath,
  holdRoute,
  pageMessagesFrom,
  provider,
  sessionHref,
} from "../utils/app"
import { readPromptHistory } from "../utils/drafts"
import { mockWorkspace, openDraft, openSession, type WorkspaceInput } from "../utils/workspace"
import { mockPluginsActivating, type MockServerConfig } from "../utils/mock-server"

test.use({ permissions: ["clipboard-read", "clipboard-write"] })

test("the composer shows its caret, never a focus ring, however focus arrives", async ({ page }) => {
  const view = await openSession(page, { name: "ComposerKeyboardFocus" })

  const frame = page.locator('[data-component="composer"]').filter({ has: view.editor })

  await expect(view.editor).toBeFocused()
  await expect(frame).toHaveCSS("outline-style", "none")

  await page.keyboard.press("Shift+Tab")
  await expect(view.editor).not.toBeFocused()
  await page.keyboard.press("Tab")
  await expect(view.editor).toBeFocused()
  await expect(frame).toHaveCSS("outline-style", "none")
  await expect(view.editor).toHaveCSS("outline-style", "none")

  const modifier = await page.evaluate(() => (/Mac/i.test(navigator.platform) ? "Meta" : "Control"))

  const dialog = page.getByRole("dialog")

  await page.keyboard.press(`${modifier}+Shift+p`)
  await expect(dialog.getByRole("combobox")).toBeFocused()
  await page.keyboard.press("Escape")
  await expect(view.editor).toBeFocused()
  await expect(frame).toHaveCSS("outline-style", "none")

  await view.editor.click()
  await expect(view.editor).toBeFocused()
  await expect(frame).toHaveCSS("outline-style", "none")
  await page.keyboard.type("Still quiet")
  await expect(frame).toHaveCSS("outline-style", "none")
  await page.keyboard.press(`${modifier}+Shift+p`)
  await expect(dialog.getByRole("combobox")).toBeFocused()
  await page.mouse.click(20, 200)
  await expect(dialog).toBeHidden()
  await expect(view.editor).toBeFocused()
  await expect(frame).toHaveCSS("outline-style", "none")
})

test("mention a session by title, send its stable token, and open its own tab", async ({ page }) => {
  const target = "ses_0123456789abcdefghijklmnop"
  const prompts: Parameters<NonNullable<MockServerConfig["onPrompt"]>>[0]["body"][] = []

  const view = await openSession(page, {
    name: "SessionMentions",
    findFiles: () => [],
    sessions: [
      { id: "ses_mentions_source", title: "Review the plan" },
      { id: target, title: "Auth middleware" },
      { id: "ses_0123456789authtokensabcdef", title: "Auth tokens" },
      { id: "ses_0123456789authreviewabcdef", title: "Auth review" },
      { id: "ses_0123456789authloggingabcde", title: "Auth logging" },
      { id: "ses_0123456789authsessionsabcd", title: "Auth sessions" },
      { id: "ses_0123456789authscopesabcdef", title: "Auth scopes" },
    ],
    seed: { tabs: ["ses_mentions_source"] },
    onPrompt: (input) => void prompts.push(input.body),
  })

  const suggestions = page.locator('[data-component="composer-suggestions"]')

  await view.editor.fill("Compare with @Auth")
  await expect(suggestions.locator('[data-suggestion-id^="session:"]')).toHaveCount(5)
  await view.editor.pressSequentially(" mid")
  await suggestions.getByRole("option", { name: /Auth middleware/ }).click()
  await expect(view.editor.locator('[data-mention="session"]')).toHaveText("@Auth middleware")
  // The mention's context menu copies the ID it stands for; the rest of the editor keeps the native menu.
  await view.editor.locator('[data-mention="session"]').click({ button: "right" })
  await page.getByRole("menuitem", { name: "Copy Session ID", exact: true }).click()
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(target)
  await expect(page.getByRole("menu")).toHaveCount(0)
  await view.editor.press("End")
  await view.editor.press("Enter")
  await expect.poll(() => prompts.length).toBe(1)
  expect(prompts[0]?.text).toBe(`Compare with @session:${target} `)
  const message = page.locator('[data-timeline-row="UserMessage"]')
  const chip = message.getByRole("button", { name: "@Auth middleware", exact: true })
  await expect(chip).toBeVisible()
  await chip.click()
  await expect(page).toHaveURL(new RegExp(`${target}$`))
  await expect(page.locator("[data-titlebar-tab-link]").filter({ hasText: "Review the plan" })).toHaveCount(1)
  await expect(page.locator('[data-titlebar-tab-slot][data-active="true"]')).toContainText("Auth middleware")
})

test("a bare @ lists sessions, and a multi-word title matches while file search is slow", async ({ page }) => {
  const target = "ses_0123456789opencodeconsolex"
  const prompts: Parameters<NonNullable<MockServerConfig["onPrompt"]>>[0]["body"][] = []

  const view = await openSession(page, {
    name: "SessionMentionSearch",
    findFiles: () => [],
    sessions: [
      { id: "ses_mention_search_source", title: "Review the plan" },
      { id: "ses_0123456789homesessionabcde", title: "HOME" },
      { id: target, title: "OPENCODE CONSOLE" },
      { id: "ses_0123456789backhomeabcdefgh", title: "Back home", created: T0 + 2 },
      {
        id: "ses_0123456789otherprojecthome",
        title: "HOME elsewhere",
        projectID: "proj_other",
        directory: "C:/OpenCode/Other",
        created: T0 + 3,
      },
    ],
    seed: { tabs: ["ses_mention_search_source"] },
    onPrompt: (input) => void prompts.push(input.body),
  })

  const suggestions = page.locator('[data-component="composer-suggestions"]')
  const files = await holdRoute(page, (url) => url.pathname === "/api/fs/find")

  // A bare @ offers only this project's sessions.
  await view.editor.pressSequentially("Compare with @")
  await expect(suggestions.getByRole("option", { name: /HOME/ })).toBeVisible()
  await expect(suggestions.getByRole("option", { name: /OPENCODE CONSOLE/ })).toBeVisible()
  await expect(suggestions.getByRole("option", { name: /HOME elsewhere/ })).toHaveCount(0)

  // Typed matches rank this project first, then the exact title, a title start and a later word, ahead of recency.
  await view.editor.pressSequentially("home")
  await expect(suggestions.locator('[data-suggestion-id^="session:"]')).toContainText([
    /HOME(?! elsewhere)/,
    "Back home",
    "HOME elsewhere",
  ])
  await view.editor.press("Backspace")
  await view.editor.press("Backspace")
  await view.editor.press("Backspace")
  await view.editor.press("Backspace")

  await view.editor.pressSequentially("open")
  await files.arrived
  await view.editor.pressSequentially(" con")
  await expect(suggestions.getByRole("option", { name: /HOME/ })).toHaveCount(0)
  await expect(suggestions.locator("[data-suggestion-id][data-active]")).toContainText("OPENCODE CONSOLE")
  await view.editor.press("Enter")
  await expect(view.editor.locator('[data-mention="session"]')).toHaveText("@OPENCODE CONSOLE")
  files.release()

  // Prose after a completed mention neither reopens the popover nor lets it take Enter.
  await view.editor.pressSequentially("on code")
  await expect(suggestions).toBeHidden()
  await view.editor.press("Enter")
  await expect.poll(() => prompts.length).toBe(1)
  expect(prompts[0]?.text).toBe(`Compare with @session:${target} on code`)

  // A space after a full title ends a typed mention, so the rest stays prose.
  await view.editor.pressSequentially("@home")
  await expect(suggestions.getByRole("option", { name: /^HOME SessionMentionSearch$/ })).toBeVisible()
  await view.editor.pressSequentially(" now")
  await expect(suggestions).toBeHidden()
  await view.editor.press("Enter")
  await expect.poll(() => prompts.length).toBe(2)
  expect(prompts[1]?.text).toBe("@home now")
})

test("closing the @ menu aborts its session search", async ({ page }) => {
  const view = await openSession(page, {
    name: "SessionMentionAbort",
    findFiles: () => [],
    sessions: [{ id: "ses_mention_abort_source", title: "Review the plan" }],
    seed: { tabs: ["ses_mention_abort_source"] },
  })

  const suggestions = page.locator('[data-component="composer-suggestions"]')
  const search = await holdRoute(page, /\/api\/session\?.*search=auth(&|$)/)

  try {
    await view.editor.pressSequentially("@auth")
    const request = await search.arrived

    const failed = page.waitForEvent("requestfailed", {
      predicate: (candidate) => candidate === request,
      timeout: 10_000,
    })

    await view.editor.press("Escape")
    await expect(suggestions).toBeHidden()
    expect((await failed).failure()?.errorText).toBe("net::ERR_ABORTED")
  } finally {
    search.release()
  }
})

test("the free usage limit opens the Go dialog once, swaps the composer for the free limit panel, and restores the prompt", async ({
  page,
  context,
}) => {
  await page.clock.setFixedTime(T0)
  await context.route("https://**", (route) => route.fulfill({ body: "Sign in" }))
  const sessionID = "ses_free_limit"
  const model = { id: "big-pickle", providerID: "opencode" }
  const state = { authorized: false }

  const view = await openSession(page, {
    name: "FreeLimit",
    sessions: [{ id: sessionID, agent: "build", model }],
    onFileWrite: () => undefined,
    provider: () => ({
      all: [
        {
          id: "opencode",
          name: "OpenCode",
          models: {
            "big-pickle": {
              id: "big-pickle",
              name: "Big Pickle",
              cost: { input: 0, output: 0 },
              limit: { context: 200_000 },
            },
          },
        },
        ...(state.authorized
          ? [
              {
                id: "opencode-go",
                integrationID: "opencode",
                name: "Anomaly / OpenCode Go",
                models: {
                  "glm-5-go": {
                    id: "glm-5-go",
                    name: "GLM-5 Go",
                    cost: { input: 1, output: 1 },
                    limit: { context: 200_000 },
                  },
                },
              },
            ]
          : []),
      ],
      connected: state.authorized ? ["opencode", "opencode-go"] : ["opencode"],
      default: { build: "opencode/big-pickle" },
    }),
    integrations: () => [
      {
        id: "opencode",
        name: "OpenCode",
        methods: [
          { id: "device", type: "oauth", label: "OpenCode account" },
          { type: "key", label: "API key (service account)" },
        ],
        connections: state.authorized
          ? [{ type: "credential", id: "cred_console", label: "Anomaly", method: "oauth" }]
          : [],
      },
      { id: "opencode-go", name: "OpenCode Go", methods: [{ type: "key" }], connections: [] },
    ],
    onIntegrationOAuth: () => ({ url: "https://auth.example.test/device?user_code=GOGO-1234" }),
    onIntegrationOAuthStatus: () => {
      state.authorized = true

      return "complete"
    },
    pageMessages: () => ({
      items: [
        { id: "msg_free_user", type: "user", text: "Refactor the parser", time: { created: T0 } },
        { id: "msg_free_assistant", type: "assistant", agent: "build", model, content: [], time: { created: T0 + 1 } },
      ],
    }),
  })

  await expect(page.getByText("Refactor the parser", { exact: true })).toBeVisible()

  const error = {
    type: "provider.free-limit",
    message: "Free usage limit reached.",
    status: 429,
    retryAfterMs: 3_600_000,
  }

  const durable = (seq: number) => ({ aggregateID: sessionID, seq, version: 1 as const })
  const location = { directory: view.directory }

  await view.push([
    {
      id: "evt_free_limit_1",
      created: T0 + 2,
      type: "session.step.failed",
      location,
      durable: durable(1),
      data: { sessionID, assistantMessageID: "msg_free_assistant", error },
    },
  ])

  const upsell = page.getByRole("dialog", { name: "Free limit reached" })
  await expect(upsell).toContainText("Your free messages reset at")
  await expect(page.getByText(/^You've used today's free messages\. They reset at /)).toBeVisible()
  // With no paid provider the panel stands in for the composer until Go is connected.
  await expect(page.locator('[data-component="session-free-limit"]')).toContainText("Free usage resets at")
  await expect(view.editor).toHaveCount(0)
  await expect(page.getByText("Free usage limit reached.")).toHaveCount(0)

  // Subscribe -> OpenCode sign-in -> choosing the workspace's Go model switches the model in the current session
  // without opening a new draft tab.
  await upsell.getByRole("button", { name: "Subscribe", exact: true }).click()
  const connect = page.getByRole("dialog", { name: "Connect OpenCode", exact: true })
  await connect.getByRole("button", { name: "Sign in with OpenCode", exact: true }).click()
  const connected = page.getByRole("dialog", { name: "Connected to OpenCode" })
  await connected.getByRole("combobox", { name: "Search OpenCode models", exact: true }).fill("glm")
  await connected.getByRole("option", { name: "GLM-5 Go", exact: true }).click()
  await expect(page.getByRole("dialog")).toHaveCount(0)
  await expectPath(page, sessionHref(sessionID))
  await expect(page.locator("[data-titlebar-tab-slot]")).toHaveCount(1)
  await expect(page.locator('[data-action="composer-model"]')).toContainText("GLM-5 Go")
  await expect(view.editor).toHaveText("Refactor the parser")

  // After the 24-hour window, "Don't show again" permanently suppresses the dialog across reloads, and an attachment-only draft survives.
  const day2 = T0 + 2 * 86_400_000
  await page.clock.setFixedTime(day2)

  await view.push([
    {
      id: "evt_free_limit_2",
      created: day2 + 1,
      type: "session.step.started",
      location,
      durable: durable(2),
      data: { sessionID, assistantMessageID: "msg_free_assistant_2", agent: "build", model, started: day2 + 1 },
    },
    {
      id: "evt_free_limit_3",
      created: day2 + 2,
      type: "session.step.failed",
      location,
      durable: durable(3),
      data: { sessionID, assistantMessageID: "msg_free_assistant_2", error },
    },
  ])

  await upsell.getByRole("button", { name: "Don't show again", exact: true }).click()
  await expect(upsell).toHaveCount(0)

  const later = T0 + 4 * 86_400_000
  await page.clock.setFixedTime(later)
  await page.reload()
  await expect(view.editor).toBeVisible()
  await view.editor.fill("")
  await page.locator('input[type="file"]').setInputFiles({
    name: "diagram.png",
    mimeType: "image/png",
    buffer: Buffer.from("png-bytes"),
  })
  await expect(
    page.locator('[data-component="composer-attachments"]').getByRole("img", { name: "diagram.png", exact: true }),
  ).toBeVisible()

  await view.push([
    {
      id: "evt_free_limit_4",
      created: later + 3,
      type: "session.step.started",
      location,
      durable: durable(4),
      data: { sessionID, assistantMessageID: "msg_free_assistant_3", agent: "build", model, started: later + 3 },
    },
    {
      id: "evt_free_limit_5",
      created: later + 4,
      type: "session.step.failed",
      location,
      durable: durable(5),
      data: { sessionID, assistantMessageID: "msg_free_assistant_3", error },
    },
  ])

  await expect(page.getByRole("status").filter({ hasText: "You've used today's free messages." })).toBeVisible()
  await expect(page.getByRole("dialog")).toHaveCount(0)
  await expect(
    page.locator('[data-component="composer-attachments"]').getByRole("img", { name: "diagram.png", exact: true }),
  ).toBeVisible()
  await expect(view.editor).toHaveText("")
})

for (const action of ["tray", "picker"] as const) {
  test(`the Go usage limit restores the prompt and dismisses the tray when switching models through the ${action}`, async ({
    page,
    context,
  }) => {
    await page.clock.setFixedTime(T0)
    await context.route("https://opencode.ai/**", (route) => route.fulfill({ body: "Go" }))
    const sessionID = "ses_go_limit"
    const model = { id: "glm-5-go", providerID: "opencode-go" }

    const view = await openSession(page, {
      name: "GoLimit",
      sessions: [{ id: sessionID, agent: "build", model }],
      onFileWrite: () => undefined,
      provider: () => ({
        all: [
          {
            id: "opencode",
            name: "OpenCode",
            models: {
              "big-pickle": {
                id: "big-pickle",
                name: "Big Pickle",
                cost: { input: 0, output: 0 },
                limit: { context: 200_000 },
              },
            },
          },
          {
            id: "opencode-go",
            name: "OpenCode Go",
            models: {
              "glm-5-go": {
                id: "glm-5-go",
                name: "GLM-5 Go",
                cost: { input: 1, output: 1 },
                limit: { context: 200_000 },
              },
            },
          },
        ],
        connected: ["opencode", "opencode-go"],
        default: { build: "opencode-go/glm-5-go" },
      }),
      pageMessages: () => ({
        items: [
          { id: "msg_go_user", type: "user", text: "Refactor the parser", time: { created: T0 } },
          { id: "msg_go_assistant", type: "assistant", agent: "build", model, content: [], time: { created: T0 + 1 } },
        ],
      }),
    })

    await expect(page.getByText("Refactor the parser", { exact: true })).toBeVisible()
    // Loading the selected model clears the tray, just like switching models does.
    const modelButton = page.locator('[data-action="composer-model"]')
    await expect(modelButton).toContainText("GLM-5 Go")

    // The refusal OpenCode Console sends a Go subscriber at a limit, as core records it.
    const goPage = "https://opencode.ai/console/wrk_go_limit/go"

    // Console offers the workspace's next step, Use balance, in the refusal's metadata.
    const body = {
      type: "error",
      error: { type: "GoUsageLimitError", message: "Go usage limit exceeded" },
      metadata: {
        workspace: "wrk_go_limit",
        limitName: "5 hour",
        action: { kind: "extra_usage", url: `${goPage}?use_balance=1` },
      },
    }

    await view.push([
      {
        id: "evt_go_limit_1",
        created: T0 + 2,
        type: "session.step.failed",
        location: { directory: view.directory },
        durable: { aggregateID: sessionID, seq: 1, version: 1 },
        data: {
          sessionID,
          assistantMessageID: "msg_go_assistant",
          error: {
            type: "provider.go-limit",
            message: "OpenCode Go 5 hour usage limit reached.",
            status: 429,
            response: { body: JSON.stringify(body) },
            retryAfterMs: 3_600_000,
          },
        },
      },
    ])

    const tray = page.locator('[data-component="session-go-limit-tray"]')
    await expect(tray).toContainText(/Go 5-hour limit reached\. It resets at .+?\./)
    await expect(
      page.getByRole("status").filter({ hasText: /^You've reached your OpenCode Go 5-hour limit\. It resets at / }),
    ).toBeVisible()
    await expect(view.editor).toHaveText("Refactor the parser")
    await expect(page.getByText("OpenCode Go 5 hour usage limit reached.")).toHaveCount(0)
    await expect(page.getByRole("dialog")).toHaveCount(0)

    // Use balance is turned on from the workspace's Go page in OpenCode Console.
    const popup = page.waitForEvent("popup")
    await tray.getByRole("button", { name: "Turn on Use balance", exact: true }).click()
    await expect(await popup).toHaveURL(`${goPage}?use_balance=1`)

    if (action === "tray") await tray.getByRole("button", { name: "Switch to a free model", exact: true }).click()

    if (action === "picker") {
      await modelButton.click()
      const picker = page.getByRole("dialog", { name: "Select model", exact: true })
      await picker.getByRole("combobox", { name: "Search models", exact: true }).fill("Big Pickle")
      await picker.getByRole("option", { name: /Big Pickle/ }).click()
    }

    await expect(modelButton).toContainText("Big Pickle")
    await expect(tray).toHaveCount(0)
    await expect(view.editor).toHaveText("Refactor the parser")
  })
}

test("a Go-active free limit restores the prompt and opens Go's models", async ({ page, context }) => {
  await page.clock.setFixedTime(T0)
  await context.route("https://opencode.ai/**", (route) => route.fulfill({ body: "Go" }))
  const sessionID = "ses_go_active"
  const model = { id: "big-pickle", providerID: "opencode" }

  const view = await openSession(page, {
    name: "GoActive",
    sessions: [{ id: sessionID, agent: "build", model }],
    provider: () => ({
      all: [
        {
          id: "opencode",
          name: "OpenCode",
          models: {
            "big-pickle": {
              id: "big-pickle",
              name: "Big Pickle",
              cost: { input: 0, output: 0 },
              limit: { context: 200_000 },
            },
          },
        },
        {
          id: "opencode-go",
          name: "OpenCode Go",
          models: {
            "glm-5-go": {
              id: "glm-5-go",
              name: "GLM-5 Go",
              cost: { input: 1, output: 1 },
              limit: { context: 200_000 },
            },
          },
        },
      ],
      connected: ["opencode", "opencode-go"],
      default: { build: "opencode/big-pickle" },
    }),
    pageMessages: () => ({
      items: [
        { id: "msg_go_active_user", type: "user", text: "Refactor the parser", time: { created: T0 } },
        {
          id: "msg_go_active_assistant",
          type: "assistant",
          agent: "build",
          model,
          content: [],
          time: { created: T0 + 1 },
        },
      ],
    }),
  })

  const body = {
    type: "error",
    error: {
      type: "FreeLimitGoActiveError",
      message:
        "Free usage limit reached. This workspace has OpenCode Go: switch to an OpenCode Go model to keep going.",
    },
    metadata: { workspace: "wrk_go_active", reason: "go_active" },
  }

  await view.push([
    {
      id: "evt_go_active_1",
      created: T0 + 2,
      type: "session.step.failed",
      location: { directory: view.directory },
      durable: { aggregateID: sessionID, seq: 1, version: 1 },
      data: {
        sessionID,
        assistantMessageID: "msg_go_active_assistant",
        error: {
          type: "provider.go-active",
          message: "OpenCode Go is active. Switch to an OpenCode Go model to keep going.",
          status: 429,
          response: { body: JSON.stringify(body) },
        },
      },
    },
  ])

  const tray = page.locator('[data-component="session-go-limit-tray"]')

  await expect(tray).toContainText("OpenCode Go is active.")
  await expect(tray).toContainText("Switch to an OpenCode Go model to keep going.")
  await expect(tray.getByRole("button", { name: "Turn on Use balance", exact: true })).toHaveCount(0)
  await expect(tray.getByRole("button", { name: "Switch to a free model", exact: true })).toHaveCount(0)
  await expect(view.editor).toHaveText("Refactor the parser")

  await tray.getByRole("button", { name: "Choose a Go model", exact: true }).click()

  const picker = page.getByRole("dialog", { name: "Select model", exact: true })
  await expect(picker.getByRole("option", { name: /GLM-5 Go/ })).toBeVisible()
  await expect(picker.getByRole("option", { name: /Big Pickle/ })).toHaveCount(0)
  await picker.getByRole("option", { name: /GLM-5 Go/ }).click()

  await expect(page.locator('[data-action="composer-model"]')).toContainText("GLM-5 Go")
  await expect(tray).toHaveCount(0)
  await expect(view.editor).toHaveText("Refactor the parser")
})

test("a Go refusal's timeline line keeps Console's step after a reload", async ({ page, context }) => {
  await page.clock.setFixedTime(T0)
  await context.route("https://opencode.ai/**", (route) => route.fulfill({ body: "Go" }))
  const sessionID = "ses_go_step"
  const model = { id: "glm-5-go", providerID: "opencode-go" }
  const goPage = "https://opencode.ai/console/wrk_go/go"

  const message =
    "Your OpenCode Go subscription has ended. Get it back at https://opencode.ai/console/wrk_go/go?comeback=1."

  // The refusal as the session stored it, so it shows the same after the page reloads.
  const refused = {
    id: "msg_go_step_assistant",
    type: "assistant",
    agent: "build",
    model,
    content: [],
    finish: "error",
    error: {
      type: "provider.go-access",
      message,
      status: 403,
      response: {
        body: JSON.stringify({
          error: { type: "permission_error", message },
          metadata: {
            workspace: "wrk_go",
            reason: "ended",
            product: "go-teams",
            action: { kind: "renew", url: `${goPage}?comeback=1` },
          },
        }),
      },
    },
    time: { created: T0 + 1, completed: T0 + 2 },
  }

  await openSession(page, {
    name: "GoStep",
    sessions: [{ id: sessionID, agent: "build", model }],
    pageMessages: () => ({
      items: [{ id: "msg_go_step_user", type: "user", text: "Refactor the parser", time: { created: T0 } }, refused],
    }),
  })

  const line = page.getByRole("status").filter({ hasText: /^OpenCode Go Teams has ended\./ })
  const step = line.getByRole("link", { name: "Renew Go Teams", exact: true })

  await expect(step).toHaveAttribute("href", `${goPage}?comeback=1`)
  await page.reload()
  await expect(step).toHaveAttribute("href", `${goPage}?comeback=1`)

  const popup = page.waitForEvent("popup")

  await step.click()
  await expect(await popup).toHaveURL(`${goPage}?comeback=1`)
})

test("an empty balance behind Go's Use balance reads as a line with Console's step, not an error", async ({
  page,
  context,
}) => {
  await page.clock.setFixedTime(T0)
  await context.route("https://opencode.ai/**", (route) => route.fulfill({ body: "Go" }))
  const model = { id: "glm-5-go", providerID: "opencode-go" }
  const billing = "https://opencode.ai/console/wrk_go/billing?credits=1"
  const message = "Your OpenCode Go limit is used up. Use balance is on, but your balance is empty."

  const refused = (
    id: string,
    metadata: { workspace: string; source: string; action?: { kind: string; url: string } },
  ): SessionMessageAssistant => ({
    id,
    type: "assistant",
    agent: "build",
    model,
    content: [],
    finish: "error",
    error: {
      type: "provider.quota",
      message,
      status: 402,
      response: {
        body: JSON.stringify({ type: "error", error: { type: "CreditsError", message }, metadata }),
      },
    },
    time: { created: T0 + 1, completed: T0 + 2 },
  })

  await openSession(page, {
    name: "GoBalance",
    sessions: [{ id: "ses_go_balance", agent: "build", model }],
    pageMessages: () => ({
      items: [
        { id: "msg_go_balance_user", type: "user" as const, text: "Refactor the parser", time: { created: T0 } },
        refused("msg_go_balance_owner", {
          workspace: "wrk_go",
          source: "go_balance",
          action: { kind: "add_balance", url: billing },
        }),
        { id: "msg_go_balance_user_2", type: "user" as const, text: "Try again", time: { created: T0 + 3 } },
        {
          ...refused("msg_go_balance_member", { workspace: "wrk_go", source: "go_balance" }),
          time: { created: T0 + 4, completed: T0 + 5 },
        },
      ],
    }),
  })

  // The owner's line links Console's step; without one, the line says who can take it.
  const lines = page.locator('[data-timeline-row="Error"]').getByRole("status")
  const step = lines.first().getByRole("link", { name: "Add balance", exact: true })

  await expect(lines).toHaveText([
    "OpenCode Go limit used up. Your balance has run out. · Add balance",
    "OpenCode Go limit used up. Your balance has run out. An owner or admin can add balance.",
  ])
  await expect(step).toHaveAttribute("href", billing)
  await expect(page.getByText(message)).toHaveCount(0)

  const popup = page.waitForEvent("popup")

  await step.click()
  await expect(await popup).toHaveURL(billing)
})

for (const width of [1440, 1024]) {
  test(`at ${width}px, Go's refusals and limits offer the steps OpenCode Console sends in full`, async ({
    page,
    context,
  }) => {
    await page.setViewportSize({ width, height: 900 })
    await page.clock.setFixedTime(T0)
    await context.route("https://opencode.ai/**", (route) => route.fulfill({ body: "Go" }))
    const sessionID = "ses_go_steps"
    const model = { id: "glm-5-go", providerID: "opencode-go" }
    const goPage = "https://opencode.ai/console/wrk_go/go"

    const view = await openSession(page, {
      name: "GoNotices",
      sessions: [{ id: sessionID, agent: "build", model }],
      onFileWrite: () => undefined,
      provider: () => ({
        all: [
          {
            id: "opencode-go",
            name: "OpenCode Go",
            models: {
              "glm-5-go": {
                id: "glm-5-go",
                name: "GLM-5 Go",
                cost: { input: 1, output: 1 },
                limit: { context: 200_000 },
              },
            },
          },
        ],
        connected: ["opencode-go"],
        default: { build: "opencode-go/glm-5-go" },
      }),
      pageMessages: () => ({
        items: [
          { id: "msg_go_user", type: "user", text: "Refactor the parser", time: { created: T0 } },
          { id: "msg_go_assistant", type: "assistant", agent: "build", model, content: [], time: { created: T0 + 1 } },
        ],
      }),
    })

    await expect(page.getByText("Refactor the parser", { exact: true })).toBeVisible()
    await expect(page.locator('[data-action="composer-model"]')).toContainText("GLM-5 Go")

    const message = "An active OpenCode Go subscription is required to use OpenCode Go models."

    const failed = (
      seq: number,
      error: { type: string; message: string; status: number; retryAfterMs?: number; response: { body: string } },
    ) => ({
      id: `evt_go_steps_${seq}`,
      created: T0 + 1 + seq,
      type: "session.step.failed",
      location: { directory: view.directory },
      durable: { aggregateID: sessionID, seq, version: 1 },
      data: { sessionID, assistantMessageID: "msg_go_assistant", error },
    })

    await view.push([
      failed(1, {
        type: "provider.go-access",
        message,
        status: 403,
        response: {
          body: JSON.stringify({
            error: { type: "permission_error", message },
            metadata: { workspace: "wrk_go", reason: "ended", action: { kind: "renew", url: `${goPage}?comeback=1` } },
          }),
        },
      }),
    ])

    const tray = page.locator('[data-component="session-go-limit-tray"]')

    // The sentence that says when Go comes back wraps instead of being cut off.
    const unclipped = async (text: string | RegExp) => {
      const sentence = tray.locator('[data-slot="session-go-limit-message"]')
      await expect(sentence).toContainText(text)
      expect(
        await sentence.evaluate(
          (node) => node.scrollWidth <= node.clientWidth && node.scrollHeight <= node.clientHeight,
        ),
      ).toBe(true)
    }

    await unclipped("OpenCode Go has ended. Your sessions and settings are unchanged.")
    await expect(
      page
        .getByRole("status")
        .filter({ hasText: /^OpenCode Go has ended\./ })
        .getByRole("link", { name: "Renew Go", exact: true }),
    ).toHaveAttribute("href", `${goPage}?comeback=1`)
    await expect(page.getByText(message)).toHaveCount(0)
    const renew = page.waitForEvent("popup")
    await tray.getByRole("button", { name: "Renew Go", exact: true }).click()
    await expect(await renew).toHaveURL(`${goPage}?comeback=1`)

    await view.push([
      failed(2, {
        type: "provider.go-limit",
        message: "OpenCode Go 5 hour usage limit reached.",
        status: 429,
        retryAfterMs: 3_600_000,
        response: {
          body: JSON.stringify({
            type: "error",
            error: { type: "GoUsageLimitError", message: "OpenCode Go usage limit reached" },
            metadata: {
              workspace: "wrk_go",
              limitName: "5 hour",
              product: "go",
              action: { kind: "extra_usage", url: `${goPage}?use_balance=1` },
              secondary: { kind: "upgrade", url: `${goPage}?upgrade=1` },
            },
          }),
        },
      }),
    ])

    await unclipped(/^OpenCode Go 5-hour limit reached\. It resets at .+?\./)
    await expect(tray.getByRole("button", { name: "Turn on Use balance", exact: true })).toBeVisible()

    const line = page
      .getByRole("status")
      .filter({ hasText: /^You've reached your OpenCode Go 5-hour limit\. It resets at / })

    // The line offers the same steps as the tray, in the same order.
    await expect(line.getByRole("link")).toHaveText(["Turn on Use balance", "Upgrade to Go Plus"])
    await expect(line.getByRole("link", { name: "Turn on Use balance", exact: true })).toHaveAttribute(
      "href",
      `${goPage}?use_balance=1`,
    )
    await expect(line.getByRole("link", { name: "Upgrade to Go Plus", exact: true })).toHaveAttribute(
      "href",
      `${goPage}?upgrade=1`,
    )
    const upgrade = page.waitForEvent("popup")
    await tray.getByRole("button", { name: "Upgrade to Go Plus", exact: true }).click()
    await expect(await upgrade).toHaveURL(`${goPage}?upgrade=1`)

    await view.push([
      failed(3, {
        type: "provider.go-access",
        message,
        status: 403,
        response: {
          body: JSON.stringify({
            error: { type: "permission_error", message },
            metadata: {
              workspace: "wrk_go",
              reason: "lapsed",
              product: "go-plus",
              action: { kind: "pay", url: `${goPage}?pay=next-month` },
            },
          }),
        },
      }),
    ])
    // Go Plus names itself.
    await unclipped("OpenCode Go Plus is waiting for its renewal. It comes back as soon as next month is paid.")
    await expect(
      page
        .getByRole("status")
        .filter({ hasText: /^OpenCode Go Plus is waiting for its renewal. · Pay for next month$/ }),
    ).toBeVisible()
    await expect(tray.getByRole("button", { name: "Pay for next month", exact: true })).toBeVisible()

    await view.push([
      failed(4, {
        type: "provider.go-limit",
        message: "OpenCode Go monthly usage limit reached.",
        status: 429,
        retryAfterMs: 3_600_000,
        response: {
          body: JSON.stringify({
            type: "error",
            error: { type: "GoUsageLimitError", message: "OpenCode Go usage limit reached" },
            metadata: { workspace: "wrk_go", limitName: "monthly", product: "go" },
          }),
        },
      }),
    ])
    await unclipped(
      /^OpenCode Go monthly limit reached\. It resets at .+?\. An owner or admin can turn on Use balance\./,
    )
    await expect(tray.getByRole("button", { name: "Turn on Use balance", exact: true })).toHaveCount(0)

    const billing = "https://opencode.ai/console/wrk_go/billing?credits=1"

    await view.push([
      failed(5, {
        type: "provider.quota",
        message: "Your OpenCode Go limit is used up. Use balance is on, but your balance is empty.",
        status: 402,
        response: {
          body: JSON.stringify({
            type: "error",
            error: { type: "CreditsError", message: "Your OpenCode Go limit is used up." },
            metadata: { workspace: "wrk_go", source: "go_balance", action: { kind: "add_balance", url: billing } },
          }),
        },
      }),
    ])
    await unclipped("OpenCode Go limit used up. Your balance has run out.")
    const topUp = page.waitForEvent("popup")
    await tray.getByRole("button", { name: "Add balance", exact: true }).click()
    await expect(await topUp).toHaveURL(billing)
  })
}

test("a Go limit the session view missed shows from history once, even after leaving and coming back", async ({
  page,
  context,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 })
  await page.clock.setFixedTime(T0)
  await context.route("https://opencode.ai/**", (route) => route.fulfill({ body: "Go" }))
  const sessionID = "ses_go_missed"
  const otherID = "ses_go_missed_other"
  const model = { id: "glm-5-go", providerID: "opencode-go" }
  const goPage = "https://opencode.ai/console/wrk_go/go"

  const error = {
    type: "provider.go-limit",
    message: "OpenCode Go 5 hour usage limit reached.",
    status: 429,
    retryAfterMs: 3_600_000,
    response: {
      body: JSON.stringify({
        type: "error",
        error: { type: "GoUsageLimitError", message: "OpenCode Go usage limit reached" },
        metadata: {
          workspace: "wrk_go",
          limitName: "5 hour",
          product: "go",
          action: { kind: "extra_usage", url: `${goPage}?use_balance=1` },
          secondary: { kind: "upgrade", url: `${goPage}?upgrade=1` },
        },
      }),
    },
  }

  // The refusal reached the client before this view listened for the session (a new session's first prompt is sent
  // while the draft is still becoming the session), so only the history has it: no event is pushed.
  const view = await openSession(page, {
    name: "GoMissed",
    sessions: [
      { id: sessionID, agent: "build", model },
      { id: otherID, title: "Other session" },
    ],
    provider: () => ({
      all: [
        {
          id: "opencode-go",
          name: "OpenCode Go",
          models: {
            "glm-5-go": {
              id: "glm-5-go",
              name: "GLM-5 Go",
              cost: { input: 1, output: 1 },
              limit: { context: 200_000 },
            },
          },
        },
      ],
      connected: ["opencode-go"],
      default: { build: "opencode-go/glm-5-go" },
    }),
    seed: { tabs: [sessionID, otherID] },
    pageMessages: pageMessagesFrom({
      [otherID]: [],
      [sessionID]: [
        { id: "msg_missed_user", type: "user", text: "Refactor the parser", time: { created: T0 - 3 } },
        {
          id: "msg_missed_assistant",
          type: "assistant",
          agent: "build",
          model,
          content: [],
          finish: "error",
          error,
          time: { created: T0 - 2, completed: T0 - 1 },
        },
        { id: "msg_missed_idle", type: "idle", outcome: "failed", error, time: { created: T0 - 1 } },
      ],
    }),
  })

  const tray = page.locator('[data-component="session-go-limit-tray"]')

  await expect(tray).toContainText(/^OpenCode Go 5-hour limit reached\./)
  await expect(tray.getByRole("button", { name: "Turn on Use balance", exact: true })).toBeVisible()
  await expect(view.editor).toHaveText("Refactor the parser")

  // Past it, then away and back while the refusal is still fresh: neither the tray nor the prompt comes back.
  await tray.locator('[data-action="session-go-limit-dismiss"]').click()
  await view.editor.fill("")
  await expect(tray).toHaveCount(0)
  await page.locator(`[data-titlebar-tab-link][href="${sessionHref(otherID)}"]`).click()
  await expectPath(page, sessionHref(otherID))
  await page.locator(`[data-titlebar-tab-link][href="${sessionHref(sessionID)}"]`).click()
  await expectPath(page, sessionHref(sessionID))
  await expect(
    page.getByRole("status").filter({ hasText: /^You've reached your OpenCode Go 5-hour limit/ }),
  ).toBeVisible()
  await expect(tray).toHaveCount(0)
  await expect(view.editor).toHaveText("")
})

test("ChatGPT's usage limit opens the ChatGPT usage dialog", async ({ page }) => {
  await page.clock.setFixedTime(T0)
  const sessionID = "ses_chatgpt_limit"
  const model = { id: "gpt-5.5", providerID: "openai" }

  const view = await openSession(page, {
    name: "ChatGPTLimit",
    sessions: [{ id: sessionID, agent: "build", model }],
    onFileWrite: () => undefined,
    pageMessages: () => ({
      items: [
        { id: "msg_chatgpt_user", type: "user", text: "Refactor the parser", time: { created: T0 } },
        {
          id: "msg_chatgpt_assistant",
          type: "assistant",
          agent: "build",
          model,
          content: [],
          time: { created: T0 + 1 },
        },
      ],
    }),
  })

  await expect(page.getByText("Refactor the parser", { exact: true })).toBeVisible()

  await view.push([
    {
      id: "evt_chatgpt_limit_1",
      created: T0 + 2,
      type: "session.step.failed",
      location: { directory: view.directory },
      durable: { aggregateID: sessionID, seq: 1, version: 1 },
      data: {
        sessionID,
        assistantMessageID: "msg_chatgpt_assistant",
        error: {
          type: "provider.chatgpt-limit",
          message: "ChatGPT usage limit reached. Check ChatGPT Settings → Usage for details.",
          status: 429,
        },
      },
    },
  ])

  await expect(page.getByRole("dialog", { name: "ChatGPT usage limit reached" })).toBeVisible()
})

test("a catalog refresh cannot replace an existing session's model", async ({ page }) => {
  const alpha = { id: "alpha", name: "Alpha", variants: { high: {} } }
  const beta = { id: "beta", name: "Beta" }
  const catalog = { current: provider(alpha, beta) }
  const switches: unknown[] = []
  const prompts: unknown[] = []
  const sessionID = "ses_catalog_selection"
  page.on("request", (request) => {
    if (request.method() === "POST" && new URL(request.url()).pathname === `/api/session/${sessionID}/model`)
      switches.push(request.postDataJSON())
  })

  const view = await openSession(page, {
    name: "CatalogSelection",
    sessions: [{ id: sessionID, agent: "build", model: { id: "alpha", providerID: "opencode", variant: "high" } }],
    provider: () => catalog.current,
    onPrompt: (input) => void prompts.push(input.body),
    seed: { storage: { "opencode.global.dat:model": { recent: [{ providerID: "opencode", modelID: "beta" }] } } },
  })

  const control = page.locator('[data-action="composer-model"]')
  await expect(control).toHaveText("AlphaFree")
  await view.editor.fill("Keep my selected model")

  catalog.current = provider(beta)
  await view.push([
    {
      id: "evt_catalog_missing",
      created: T0 + 1,
      type: "model.updated",
      location: { directory: view.directory },
      data: {},
    },
  ])
  await expect(control).toHaveText("alpha (unavailable)")
  await view.editor.press("Enter")
  await expect(page.getByText("Select an agent and model", { exact: true })).toBeVisible()
  await expect(view.editor).toHaveText("Keep my selected model")
  expect(switches).toEqual([])
  expect(prompts).toEqual([])

  catalog.current = provider(alpha, beta)
  await view.push([
    {
      id: "evt_catalog_restored",
      created: T0 + 2,
      type: "model.updated",
      location: { directory: view.directory },
      data: {},
    },
  ])
  await expect(control).toHaveText("AlphaFree")
  await expect(page.getByRole("button", { name: "Choose model variant", exact: true })).toHaveText("high")
  await view.editor.press("Enter")
  await expect.poll(() => prompts.length).toBe(1)
  // The session already runs Alpha high, so the send has no switch to make.
  expect(switches).toEqual([])

  catalog.current = provider(beta)
  await view.push([
    {
      id: "evt_catalog_removed",
      created: T0 + 3,
      type: "model.updated",
      location: { directory: view.directory },
      data: {},
    },
  ])
  await expect(control).toHaveText("alpha (unavailable)")
  await control.click()
  await page
    .getByRole("dialog", { name: "Select model" })
    .getByRole("button", { name: "Beta Free", exact: true })
    .click()
  await expect(control).toHaveText("BetaFree")
  await view.editor.fill("Use the replacement I chose")
  await view.editor.press("Enter")
  await expect.poll(() => prompts.length).toBe(2)
  expect(switches).toEqual([{ model: { id: "beta", providerID: "opencode" } }])
})

test("an existing session's model never shows a fallback while its agent loads", async ({ page }) => {
  const sessionID = "ses_agent_pending"
  await mockWorkspace(page, {
    name: "AgentPending",
    sessions: [{ id: sessionID, agent: "build", model: { id: "alpha", providerID: "opencode" } }],
    provider: provider({ id: "alpha", name: "Alpha" }, { id: "beta", name: "Beta" }),
    seed: { storage: { "opencode.global.dat:model": { recent: [{ providerID: "opencode", modelID: "beta" }] } } },
  })
  const agents = Promise.withResolvers<void>()
  await page.route(/\/api\/agent(\?|$)/, async (route) => {
    await agents.promise
    await route.fallback()
  })

  // Every chip text painted from the first frame, so a fallback shown for even one frame fails the test.
  await page.addInitScript(() => {
    const seen = new Set<string>()
    window.__chipTexts = seen

    const tick = () => {
      const text = document.querySelector('[data-action="composer-model"]')?.textContent

      if (text) seen.add(text)
      requestAnimationFrame(tick)
    }

    requestAnimationFrame(tick)
  })

  const catalog = ["/api/model", "/api/provider", "/api/config"].map((path) =>
    page.waitForResponse((response) => new URL(response.url()).pathname === path),
  )

  const agentRequested = page.waitForRequest((request) => new URL(request.url()).pathname === "/api/agent")
  await page.goto(sessionHref(sessionID))
  await Promise.all(catalog)
  await expect(page.locator('[data-component="composer-editor"]')).toBeEditable()

  const control = page.locator('[data-action="composer-model"]')
  // The recent model must not stand in for the session's model while its agent is unresolved. The chip may stay
  // hidden or name the session's own model, which the loaded selection then keeps.
  await agentRequested
  const agentLoaded = page.waitForResponse((response) => new URL(response.url()).pathname === "/api/agent")
  agents.resolve()
  await agentLoaded
  await expect(control).toHaveText("AlphaFree")
  expect(await page.evaluate(() => [...(window.__chipTexts ?? [])])).toEqual(["AlphaFree"])
})

test("a send pressed while the Location's plugins activate waits, Esc cancels it, and it sends once catalogs load", async ({
  page,
}) => {
  const sessionID = "ses_plugins_booting"
  const prompts: Parameters<NonNullable<MockServerConfig["onPrompt"]>>[0]["body"][] = []
  await mockWorkspace(page, {
    name: "PluginsBooting",
    sessions: [{ id: sessionID, agent: "build", model: { id: "alpha", providerID: "opencode" } }],
    provider: provider({ id: "alpha", name: "Alpha" }),
    onPrompt: (input) => void prompts.push(input.body),
  })
  // The server answers the catalogs once plugins activate, and the model list gives up first with a 503.
  await mockPluginsActivating(page)
  const held = await holdRoute(page, /\/api\/(agent|provider|model)(\?|$)/)
  const toast = page.getByText("Select an agent and model")
  const submit = page.locator('[data-action="composer-submit"]')

  try {
    await page.goto(sessionHref(sessionID))
    const editor = page.locator('[data-component="composer-editor"]')
    await expect(editor).toBeEditable()
    await held.arrived
    await editor.fill("ship it")
    await editor.press("Enter")
    await expect(submit).toHaveAttribute("aria-busy", "true")
    // Esc cancels the held send and keeps the prompt for the next press.
    await editor.press("Escape")
    await expect(submit).not.toHaveAttribute("aria-busy", "true")
    await expect(editor).toHaveText("ship it")
    await editor.press("Enter")
    await expect(submit).toHaveAttribute("aria-busy", "true")
    await expect(toast).toHaveCount(0)
    expect(prompts).toEqual([])

    held.release()
    await expect.poll(() => prompts.length).toBe(1)
    expect(prompts[0]).toMatchObject({ text: "ship it" })
    await expect(editor).toHaveText("")
    await expect(submit).not.toHaveAttribute("aria-busy", "true")
    await expect(toast).toHaveCount(0)
  } finally {
    held.release()
  }
})

test("an opened session in another Location names its model from a loaded catalog before its agents load", async ({
  page,
}) => {
  const other = "C:/OpenCode/WarmOther"
  await mockWorkspace(page, {
    name: "WarmOpen",
    sessions: [
      { id: "ses_warm_here", title: "Here", agent: "build", model: { id: "alpha", providerID: "opencode" } },
      {
        id: "ses_warm_there",
        title: "There",
        directory: other,
        location: { directory: other },
        agent: "build",
        model: { id: "beta", providerID: "opencode", variant: "high" },
      },
    ],
    provider: provider({ id: "alpha", name: "Alpha" }, { id: "beta", name: "Beta (latest)", variants: { high: {} } }),
    seed: { settings: { appearance: { tabLayout: "vertical" } } },
  })

  const control = page.locator('[data-action="composer-model"]')
  await page.goto(sessionHref("ses_warm_here"))
  await expect(control).toHaveText("AlphaFree")

  const held = await holdRoute(
    page,
    (url) =>
      ["/api/agent", "/api/config"].includes(url.pathname) && url.searchParams.get("location[directory]") === other,
  )

  try {
    await page.locator(`[data-slot="vertical-tabs"] a[href="${sessionHref("ses_warm_there", SERVER)}"]`).click()
    await held.arrived
    await expect(control).toHaveText("BetaFree")
    await expect(page.getByRole("button", { name: "Choose model variant" })).toHaveText("high")
    const painted = await control.elementHandle()

    const loaded = ["/api/agent", "/api/config"].map((path) =>
      page.waitForResponse((response) => {
        const url = new URL(response.url())

        return url.pathname === path && url.searchParams.get("location[directory]") === other
      }),
    )

    // A click before the catalog loads waits for it, and Escape gives up the wait, so the dialog cannot pop up later.
    await control.click()
    await expect(control).toHaveAttribute("aria-busy", "true")
    await page.keyboard.press("Escape")
    await expect(control).not.toHaveAttribute("aria-busy")

    // A click before the catalog loads opens the dialog once it does.
    await control.click()
    await expect(control).toHaveAttribute("aria-busy", "true")
    held.release()
    await Promise.all(loaded)
    await expect(page.getByRole("dialog")).toBeVisible()
    // The loaded selection keeps the same chip instead of replacing it.
    await expect(control).toHaveText("BetaFree")
    expect(await painted?.evaluate((element) => element.isConnected)).toBe(true)
  } finally {
    held.release()
  }
})

declare global {
  interface Window {
    __chipTexts?: Set<string>
  }
}

test("a managed composer label follows direct connections, not picker filtering or model identity", async ({
  page,
}) => {
  const sessionID = "ses_managed_provider"
  const connected = { direct: false }
  const switches: unknown[] = []
  const prompts: Parameters<NonNullable<MockServerConfig["onPrompt"]>>[0]["body"][] = []
  page.on("request", (request) => {
    if (request.method() === "POST" && new URL(request.url()).pathname === `/api/session/${sessionID}/model`)
      switches.push(request.postDataJSON())
  })

  const view = await openSession(page, {
    name: "ManagedProvider",
    sessions: [{ id: sessionID, agent: "build", model: { id: "gpt", providerID: "console-openai" } }],
    provider: () => ({
      all: [
        {
          id: "opencode",
          integrationID: "opencode",
          name: "Foo / OpenCode",
          models: {},
        },
        {
          id: "console-openai",
          canonical: "openai",
          integrationID: "opencode",
          name: "Foo / Bar",
          models: { gpt: { id: "gpt", name: "GPT" } },
        },
        ...(connected.direct
          ? [
              {
                id: "openai",
                name: "OpenAI",
                models: { "direct-model": { id: "direct-model", name: "Direct Model" } },
              },
            ]
          : []),
      ],
      connected: ["opencode", "console-openai", ...(connected.direct ? ["openai"] : [])],
      default: {},
    }),
    onPrompt: (input) => void prompts.push(input.body),
    seed: {
      storage: {
        "opencode.global.dat:model": {
          user: [
            { providerID: "console-openai", modelID: "gpt", visibility: "show" },
            { providerID: "openai", modelID: "direct-model", visibility: "show" },
          ],
        },
      },
    },
  })

  const control = page.locator('[data-action="composer-model"]')
  const picker = page.getByRole("dialog", { name: "Select model", exact: true })
  const selected = picker.locator('[data-option-key="console-openai:gpt"]')
  await expect(control).toHaveText("Foo / Bar / GPT")

  connected.direct = true
  await view.push([
    {
      id: "evt_direct_connected",
      created: T0 + 1,
      type: "provider.updated",
      location: { directory: view.directory },
      data: {},
    },
    {
      id: "evt_direct_models_connected",
      created: T0 + 2,
      type: "model.updated",
      location: { directory: view.directory },
      data: {},
    },
  ])
  await expect(control).toHaveText("OpenCode / Foo / Bar / GPT")
  await expect(control).toHaveAccessibleName("OpenCode / Foo / Bar / GPT")
  await control.click()
  const search = picker.getByRole("combobox", { name: "Search models", exact: true })
  await expect(picker.locator('[data-option-key="openai:direct-model"]')).toBeVisible()
  await search.fill("GPT")
  await expect(picker.locator('[data-option-key="openai:direct-model"]')).toHaveCount(0)
  await expect(selected).toHaveAttribute("aria-current", "true")
  await expect(control).toHaveText("OpenCode / Foo / Bar / GPT")
  await search.press("Escape")
  await expect(picker).toBeHidden()

  connected.direct = false
  await view.push([
    {
      id: "evt_direct_disconnected",
      created: T0 + 3,
      type: "provider.updated",
      location: { directory: view.directory },
      data: {},
    },
    {
      id: "evt_direct_models_disconnected",
      created: T0 + 4,
      type: "model.updated",
      location: { directory: view.directory },
      data: {},
    },
  ])
  await expect(control).toHaveText("Foo / Bar / GPT")

  await view.editor.fill("Keep the managed provider selected")
  await view.editor.press("Enter")
  await expect.poll(() => prompts.length).toBe(1)
  expect(prompts[0]).toMatchObject({ text: "Keep the managed provider selected" })
  expect(switches).toEqual([])
})

async function draft(page: Page) {
  const { editor } = await openDraft(page, { name: "ComposerDraft", provider: NO_PROVIDER })
  await editor.click()

  return editor
}

async function expectCaretVisible(input: Locator) {
  await expect
    .poll(() =>
      input.evaluate((element) => {
        const selection = window.getSelection()

        if (!selection?.isCollapsed || !selection.rangeCount || !element.contains(selection.anchorNode)) return false
        const caret = selection.getRangeAt(0).getBoundingClientRect()
        const viewport = (element.closest("[data-scrollable]") ?? element).getBoundingClientRect()

        return caret.height > 0 && caret.top >= viewport.top - 1 && caret.bottom <= viewport.bottom + 1
      }),
    )
    .toBe(true)
}

test("keeps a 25000-line crash report editable in a new session", async ({ page }) => {
  const input = await draft(page)
  const text = "Thread 0 Crashed:\n" + "0   Example  0x0000000100000000 frame + 32\n".repeat(25000) + "End of report"
  await page.evaluate((text) => navigator.clipboard.writeText(text), text)

  const events = await input.evaluateHandle((element) => {
    const events = { count: 0 }
    element.addEventListener("input", () => events.count++)

    return events
  })

  await page.keyboard.press("ControlOrMeta+V")
  await expect.poll(async () => (await input.innerText()) === text).toBe(true)
  expect(await events.evaluate((events) => events.count)).toBe(1)
  await expect(input).toBeFocused()
  await expectCaretVisible(input)
  await page.keyboard.type("!")
  await expect.poll(async () => (await input.innerText()) === text + "!").toBe(true)
  await expectCaretVisible(input)
  await page.keyboard.press("ControlOrMeta+Home")
  await page.keyboard.press("ControlOrMeta+End")
  await expectCaretVisible(input)
})

test("keeps a line added at the end of a scrolling prompt clear of the bottom fade", async ({ page }) => {
  const { editor } = await openSession(page, { name: "ComposerFade" })
  await editor.click()

  for (const line of Array.from({ length: 12 }, (_, index) => `Line ${index + 1}`)) {
    await page.keyboard.type(line)
    await page.keyboard.press("Shift+Enter")
  }

  await page.keyboard.type("Last line")
  await expect.poll(() => editor.innerText()).toMatch(/Line 12\nLast line$/)

  // The mask fades the viewport's bottom --composer-fade-bottom pixels; the last line must end above them.
  await expect
    .poll(() =>
      editor.evaluate((element) => {
        const viewport = element.closest('[data-component="composer-scroll"]')!
        const range = document.createRange()
        range.selectNodeContents(element)

        const line = Array.from(range.getClientRects()).reduce((last, rect) =>
          rect.bottom > last.bottom ? rect : last,
        )

        const fade = parseFloat(getComputedStyle(viewport).getPropertyValue("--composer-fade-bottom"))

        return Math.max(0, Math.round(line.bottom - (viewport.getBoundingClientRect().bottom - fade)))
      }),
    )
    .toBe(0)
})

test("Enter that confirms an IME candidate never sends, even after Safari's early compositionend", async ({ page }) => {
  const prompts: Parameters<NonNullable<MockServerConfig["onPrompt"]>>[0]["body"][] = []
  const view = await openSession(page, { name: "ComposerImeEnter", onPrompt: (input) => void prompts.push(input.body) })

  const enter = (keyCode: number) =>
    view.editor.evaluate(
      (element, keyCode) =>
        element.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", keyCode, bubbles: true, cancelable: true })),
      keyCode,
    )

  await view.editor.fill("にほん")
  // Safari delivers the confirming Enter after compositionend, so isComposing is false and only keyCode marks it.
  await enter(229)
  await expect(view.editor).toHaveText("にほん")
  await enter(13)
  await expect.poll(() => prompts.map((body) => body.text)).toEqual(["にほん"])
})

test.describe("touch keyboard", () => {
  test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true })

  test("Return only adds a line, even over suggestions; the touch bar and Cmd+Return send", async ({ page }) => {
    const prompts: Parameters<NonNullable<MockServerConfig["onPrompt"]>>[0]["body"][] = []

    const view = await openSession(page, {
      name: "ComposerTouchReturn",
      onPrompt: (input) => void prompts.push(input.body),
    })

    const bar = page.locator('[data-slot="composer-touch-bar"]')

    // Opening the session focuses the editor without a keyboard; the touch bar waits for a press into the editor.
    await expect(bar).toHaveCount(0)
    await view.editor.tap()
    await expect(bar).toBeVisible()
    await expect(page.locator('[data-action="composer-attach"]')).toHaveCount(0)
    await expect(view.editor).toHaveAttribute("enterkeyhint", "enter")

    await view.editor.fill("/model")
    await expect(page.locator('[data-suggestion-id="model.choose"]')).toHaveAttribute("data-active", "")
    await view.editor.press("Enter")
    await expect(page.locator('[data-component="composer-suggestions"]')).toBeHidden()
    await expect.poll(() => view.editor.innerText()).toMatch(/^\/model\n/)
    await expect(page.getByRole("dialog", { name: "Select model", exact: true })).toBeHidden()

    await view.editor.fill("first line")
    await view.editor.press("Enter")
    await view.editor.pressSequentially("second line")
    await expect.poll(() => view.editor.innerText()).toBe("first line\nsecond line")
    expect(prompts).toEqual([])

    await bar.getByRole("button", { name: "Send", exact: true }).tap()
    await expect.poll(() => prompts.map((body) => body.text)).toEqual(["first line\nsecond line"])
    await expect(view.editor).toBeEmpty()

    // A hardware keyboard, as on an iPad, still sends with Cmd+Return.
    await view.editor.fill("from the iPad keyboard")
    await view.editor.press("ControlOrMeta+Enter")
    await expect
      .poll(() => prompts.map((body) => body.text))
      .toEqual(["first line\nsecond line", "from the iPad keyboard"])
  })

  test("the / and @ keys toggle their lists, and Backspace or typing in the editor closes them", async ({ page }) => {
    const view = await openSession(page, { name: "ComposerTouchSlash" })
    const suggestions = page.locator('[data-component="composer-suggestions"]')
    const slash = page.locator('[data-slot="composer-touch-bar"] [data-action="composer-commands"]')

    await view.editor.tap()
    await slash.tap()
    await expect(suggestions).toBeVisible()
    await expect(view.editor).toHaveText("/")
    await slash.tap()
    await expect(suggestions).toBeHidden()
    await expect(view.editor).toBeEmpty()

    await slash.tap()
    await expect(suggestions).toBeVisible()
    await page.keyboard.press("Backspace")
    await expect(suggestions).toBeHidden()

    // With a draft, / opens the searchable menu instead. Backspace backs out of it and keeps the draft, from the editor
    // as well: iOS keeps the keyboard there rather than moving it to the menu's search.
    await view.editor.fill("keep me")
    await slash.tap()
    await expect(suggestions).toBeVisible()
    await view.editor.press("Backspace")
    await expect(suggestions).toBeHidden()
    await expect(view.editor).toHaveText("keep me")

    await slash.tap()
    await expect(suggestions).toBeVisible()
    // Focusing the editor programmatically leaves the caret wherever the browser puts it, so move it to the end first.
    await expect(suggestions.getByRole("combobox", { name: "Commands", exact: true })).toBeFocused()
    await view.editor.focus()
    await page.keyboard.press("End")
    await page.keyboard.type(" now")
    await expect(suggestions).toBeHidden()
    await expect(view.editor).toHaveText("keep me now")

    // @ toggles the same way, taking back only the @ it typed.
    const at = page.locator('[data-slot="composer-touch-bar"] [data-action="composer-context"]')
    await view.editor.pressSequentially(" ")
    await at.tap()
    await expect(suggestions).toBeVisible()
    await expect(view.editor).toHaveText("keep me now @")
    await at.tap()
    await expect(suggestions).toBeHidden()
    await expect(view.editor).toHaveText("keep me now ")
  })

  test("a new draft focuses the editor but waits for a tap to show the touch bar", async ({ page }) => {
    const view = await openDraft(page, { name: "ComposerTouchDraft" })
    const bar = page.locator('[data-slot="composer-touch-bar"]')

    await expect(view.editor).toBeFocused()
    await expect(bar).toHaveCount(0)
    await view.editor.tap()
    await expect(bar).toBeVisible()
  })
})

test("a key-up never moves the caret back after later navigation", async ({ page }) => {
  const input = await draft(page)
  await input.pressSequentially("first line")
  await expect(input).toHaveText("first line")

  // Navigation can land before the next frame; the cursor a key-up recorded must not overwrite it there.
  const offset = await input.evaluate(async (element) => {
    const text = document.createTreeWalker(element, NodeFilter.SHOW_TEXT).nextNode()!
    const selection = window.getSelection()!
    selection.collapse(text, 0)
    element.dispatchEvent(new KeyboardEvent("keyup", { key: "Home", bubbles: true }))
    selection.collapse(text, text.textContent!.length)
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)))

    return selection.anchorOffset
  })

  expect(offset).toBe("first line".length)
})

for (const [width, direction] of [
  [390, "rtl"],
  [1280, "ltr"],
] as const) {
  test(`reveals a multiline paste in the middle at ${width}px in ${direction}`, async ({ page }) => {
    const input = await draft(page)
    await page.setViewportSize({ width, height: 800 })
    await page.evaluate((direction) => (document.documentElement.dir = direction), direction)
    const suffix = "\nExisting trailing content".repeat(100)
    await input.fill("Before " + suffix)
    await input.press("ControlOrMeta+Home")
    await input.press("ArrowRight")
    const text = "Pasted line /tmp/example.ts 123 \u0645\u0631\u062d\u0628\u0627\n".repeat(100) + "End of paste"
    await page.evaluate((text) => navigator.clipboard.writeText(text), text)
    await page.keyboard.press("ControlOrMeta+V")
    await expect.poll(() => input.innerText()).toBe("B" + text + "efore " + suffix)
    await expectCaretVisible(input)
    await page.keyboard.type("!")
    await expect.poll(() => input.innerText()).toBe("B" + text + "!efore " + suffix)
    await expectCaretVisible(input)
  })
}

test("pastes plain text without markup and keeps native undo", async ({ page }) => {
  const input = await draft(page)

  for (const text of [
    "single line <b> &amp;",
    "first\nsecond",
    "\n\n  indented\ttext  \n\nlast\n\n",
    'literal <b>bold</b> &amp; & < > "quotes"\n<script>not code</script>\n<img src="example">',
    "first\r\nsecond\rthird",
  ]) {
    await page.evaluate((text) => navigator.clipboard.writeText(text), text)
    await page.keyboard.press("ControlOrMeta+V")
    const expected = text.replace(/\r\n?/g, "\n")
    await expect.poll(() => input.innerText()).toBe(expected)
    await expect(input.locator("b, script, img")).toHaveCount(0)
    await page.keyboard.press("ControlOrMeta+Z")
    await expect(input).toBeEmpty()
    await page.keyboard.press("ControlOrMeta+Shift+Z")
    await expect.poll(() => input.innerText()).toBe(expected)
    await page.keyboard.press("ControlOrMeta+Z")
    await expect(input).toBeEmpty()
  }
})

test("replaces only the selected text and leaves the caret after the paste", async ({ page }) => {
  const input = await draft(page)
  await page.evaluate(() => navigator.clipboard.writeText("one\ntwo"))
  await page.keyboard.type("before replace after")
  await expect(input).toHaveText("before replace after")
  await page.evaluate(() => document.fonts.ready)

  const word = await input.evaluate((element) => {
    const range = document.createRange()
    range.setStart(element.firstChild!, 7)
    range.setEnd(element.firstChild!, 14)
    const rect = range.getBoundingClientRect()

    return { x: rect.x, y: rect.y + rect.height / 2, width: rect.width }
  })

  await page.mouse.move(word.x, word.y)
  await page.mouse.down()
  await page.mouse.move(word.x + word.width, word.y, { steps: 5 })
  await page.mouse.up()
  await expect.poll(() => page.evaluate(() => window.getSelection()?.toString())).toBe("replace")
  await page.keyboard.press("ControlOrMeta+V")
  await expect.poll(() => input.innerText()).toBe("before one\ntwo after")
  await page.keyboard.press("ControlOrMeta+Z")
  await expect(input).toHaveText("before replace after")
  await page.keyboard.press("ControlOrMeta+Shift+Z")
  await expect.poll(() => input.innerText()).toBe("before one\ntwo after")
  await page.keyboard.type("!")
  await expect.poll(() => input.innerText()).toBe("before one\ntwo! after")
})

test("shows the dropzone and attaches a dropped file", async ({ page }) => {
  const writes: { path: string; directory: string; body: string }[] = []
  await openDraft(page, {
    name: "ComposerDraft",
    provider: NO_PROVIDER,
    onFileWrite: (write) => void writes.push(write),
  })
  const surface = page.locator('[data-component="new-session"]')
  const dropzone = page.locator('[data-component="session-dropzone"]')

  const transfer = await page.evaluateHandle(() => {
    const value = new DataTransfer()
    value.items.add(new File(["Dropzone fixture"], "dropzone.txt", { type: "text/plain" }))

    return value
  })

  await expect(dropzone).toHaveCount(0)
  await surface.dispatchEvent("dragover", { dataTransfer: transfer })
  await expect(dropzone).toHaveAttribute("data-visible", "true")
  await expect(dropzone).toContainText("Drop files to add")

  await surface.dispatchEvent("drop", { dataTransfer: transfer })
  await expect(page.locator('[data-component="composer-attachments"]')).toContainText("dropzone.txt")
  await expect(dropzone).toHaveCount(0)
  // The file is uploaded to its own directory in the server's temporary directory, then attached by path.
  await expect
    .poll(() => writes)
    .toEqual([
      {
        path: expect.stringMatching(/\/uploads\/[0-9a-f-]{36}\/dropzone\.txt$/),
        directory: "C:/OpenCode/ComposerDraft",
        body: "Dropzone fixture",
      },
    ])
  await expect(page.locator('[data-component="upload-progress"]')).toHaveCount(0)
  await expect(page.locator('[data-component="composer-attachments"]')).toContainText("dropzone.txt")
})

test("an attachment pasted mid-sentence leaves the text and the caret where they were", async ({ page }) => {
  const { editor } = await openDraft(page, {
    name: "ComposerDraft",
    provider: NO_PROVIDER,
    onFileWrite: () => undefined,
  })

  await editor.click()
  await page.keyboard.type("Hello world")
  await editor.press("Home")

  for (let count = 0; count < "Hello".length; count++) await editor.press("ArrowRight")

  const text = await editor.evaluateHandle((element) => element.firstChild)

  await editor.evaluate((element) => {
    const data = new DataTransfer()
    data.items.add(new File(["Attachment fixture"], "notes.txt", { type: "text/plain" }))
    element.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }))
  })
  await expect(page.locator('[data-component="composer-attachments"]')).toContainText("notes.txt")
  // A rewrite of the editor would replace this node, even when it put the caret back in the same place.
  expect(await editor.evaluate((element, node) => element.firstChild === node, text)).toBe(true)
  await page.keyboard.type(",")
  await expect(editor).toHaveText("Hello, world")
})

test("keeps one dropzone while a file drag crosses the composer, and none for a text drag", async ({ page }) => {
  const editor = await draft(page)
  await page.keyboard.type("worktree off the latest dev")
  const surface = page.locator('[data-component="new-session"]')
  const dropzone = page.locator('[data-component="session-dropzone"]')

  const text = await page.evaluateHandle(() => {
    const value = new DataTransfer()
    value.setData("text/plain", "worktree off the latest dev")

    return value
  })

  await editor.dispatchEvent("dragenter", { dataTransfer: text })
  await editor.dispatchEvent("dragover", { dataTransfer: text })
  await expect(page.locator("[data-slot='session-dropzone-blur']")).toHaveAttribute("data-visible", "false")
  await expect(dropzone).toHaveCount(0)

  const files = await page.evaluateHandle(() => {
    const value = new DataTransfer()
    value.items.add(new File(["Dropzone fixture"], "dropzone.txt", { type: "text/plain" }))

    return value
  })

  await surface.dispatchEvent("dragover", { dataTransfer: files })
  await expect(dropzone).toHaveAttribute("data-visible", "true")
  const shown = await dropzone.elementHandle()

  // Moving onto the editor's own text fires dragleave on the editor before the next dragover.
  await editor.evaluate((element, dataTransfer) => {
    const inner = element.firstElementChild ?? element

    const fire = (type: string, target: Element, relatedTarget: Element) =>
      target.dispatchEvent(new DragEvent(type, { bubbles: true, cancelable: true, dataTransfer, relatedTarget }))

    fire("dragenter", inner, element)
    fire("dragleave", element, inner)
    fire("dragover", inner, element)
  }, files)
  await expect.poll(() => shown?.evaluate((element) => element.isConnected)).toBe(true)
  await expect(dropzone).toHaveAttribute("data-visible", "true")
})

test("keeps a narrow session composer contained when invoking a built-in", async ({ page }) => {
  await page.setViewportSize({ width: 800, height: 600 })
  const { editor } = await openSession(page, { name: "ComposerCommand", provider: NO_PROVIDER })
  const composer = page.locator('[data-component="composer"]')
  await expect.poll(() => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)

  await editor.fill("keep me")
  await composer.getByRole("button", { name: "Add images and files" }).click()
  await page.getByRole("menuitem", { name: "Commands" }).click()
  await page.locator('[data-suggestion-id="model.choose"]').click()

  const dialog = page.getByRole("dialog", { name: "Select model", exact: true })
  const search = dialog.getByRole("combobox", { name: "Search models", exact: true })
  await expect(search).toBeFocused()
  await expect(editor).toHaveText("keep me")
  await page.keyboard.press("Escape")
  await expect(dialog).toBeHidden()

  await editor.fill("/model")
  await expect(page.locator('[data-suggestion-id="model.choose"]')).toHaveAttribute("data-active", "")
  await editor.press("Enter")
  await expect(search).toBeFocused()
  await expect(editor).toBeEmpty()
})

test("keeps focus in a dialog that replaces the model dialog and returns it to the composer caret", async ({
  page,
}) => {
  const { editor } = await openSession(page, {
    name: "ComposerDialogFocus",
    provider: provider({ id: "paid", name: "Paid", cost: { input: 1, output: 1 } }),
  })

  await editor.fill("keep me")
  await editor.press("End")
  await editor.press("ArrowLeft")
  await editor.press("ArrowLeft")
  await editor.press("ArrowLeft")
  // Clicking the trigger leaves focus at the caret, so the replacing dialog returns it there.
  await page.locator('[data-component="composer"] [data-action="composer-model"]').click()

  const models = page.getByRole("dialog", { name: "Select model", exact: true })
  await expect(models.getByRole("combobox", { name: "Search models", exact: true })).toBeFocused()
  await models.getByRole("button", { name: "Manage models", exact: true }).click()
  await expect(models).toBeHidden()

  const manage = page.getByRole("dialog", { name: "Manage models", exact: true })
  const search = manage.getByRole("searchbox", { name: "Search models", exact: true })
  await expect(search).toBeFocused()
  // Code behind the dialog that focuses the composer must not pull focus out of the open dialog.
  await editor.evaluate((element) => element.focus())
  await expect(search).toBeFocused()
  await page.keyboard.press("Escape")
  await expect(manage).toBeHidden()
  await expect(editor).toBeFocused()
  await page.keyboard.type(",")
  await expect(editor).toHaveText("keep, me")
})

test("lists OpenCode's free models in the model picker however old they are", async ({ page }) => {
  await page.clock.setFixedTime(T0)
  const year = { released: T0 - 365 * 24 * 60 * 60 * 1000 }
  await openSession(page, {
    name: "ComposerFreeModels",
    provider: provider(
      { id: "new-paid", name: "New Paid", cost: { input: 1, output: 1 }, time: { released: T0 } },
      { id: "old-paid", name: "Old Paid", cost: { input: 1, output: 1 }, time: year },
      { id: "big-pickle", name: "Big Pickle", cost: { input: 0, output: 0 }, time: year },
    ),
  })

  await page.locator('[data-component="composer"] [data-action="composer-model"]').click()
  const models = page.getByRole("dialog", { name: "Select model", exact: true })
  await expect(models.locator('[data-option-key="opencode:new-paid"]')).toBeVisible()
  await expect(models.locator('[data-option-key="opencode:big-pickle"]')).toBeVisible()
  await expect(models.locator('[data-option-key="opencode:old-paid"]')).toHaveCount(0)
})

test("lists slash commands in their built-in order", async ({ page }) => {
  const { editor } = await openSession(page, {
    name: "ComposerSlash",
    provider: NO_PROVIDER,
    commands: [
      { name: "init", description: "Create AGENTS.md" },
      { name: "review", description: "Review changes" },
    ],
    // A sent message enables /undo, /compact and /fork.
    pageMessages: () => ({ items: [{ id: "msg_slash", type: "user", text: "Hello", time: { created: T0 } }] }),
  })

  await editor.fill("/")
  await expect(page.locator('[data-component="composer-suggestions"] [data-suggestion-id] bdi')).toHaveText([
    "/init",
    "/review",
    "/rename",
    "/new",
    "/undo",
    "/compact",
    "/fork",
    "/export",
    "/open",
    "/terminal",
    "/mcp",
    "/model",
    "/usage",
    "/connect",
    "/reload",
    "/agent",
    "/btw",
  ])
})

test("/usage opens the Usage dialog", async ({ page }) => {
  const { editor } = await openSession(page, { name: "ComposerUsage", provider: NO_PROVIDER })

  await editor.fill("/usage")
  await expect(page.locator('[data-suggestion-id="usage.view"]')).toHaveAttribute("data-active", "")
  await editor.press("Enter")
  // The mock server reports no Console sign-in, so the dialog says so.
  const usage = page.getByRole("dialog", { name: "Usage", exact: true })
  await expect(usage.getByText("Not signed in to OpenCode Console", { exact: true })).toBeVisible()
  await expect(editor).toBeEmpty()
})

test("/reload reloads the server's configuration once and reports it", async ({ page }) => {
  const { editor } = await openSession(page, { name: "ComposerReload", provider: NO_PROVIDER })
  const reloaded = Promise.withResolvers<void>()
  let reloads = 0
  await page.route(/\/api\/location\/reload$/, async (route) => {
    reloads++
    await reloaded.promise
    await route.fulfill({ status: 204 })
  })

  await editor.fill("/reload")
  await expect(page.locator('[data-suggestion-id="config.reload"]')).toHaveAttribute("data-active", "")
  await editor.press("Enter")
  await expect(page.getByText("Reloading configuration…", { exact: true })).toBeVisible()
  // A second /reload while the first runs joins it: no second request and no second toast.
  await expect(editor).toBeEmpty()
  await editor.fill("/reload")
  await expect(page.locator('[data-suggestion-id="config.reload"]')).toHaveAttribute("data-active", "")
  await editor.press("Enter")
  await expect(editor).toBeEmpty()
  await expect(page.getByText("Reloading configuration…", { exact: true })).toHaveCount(1)
  reloaded.resolve()
  await expect(page.getByText("Configuration reloaded", { exact: true })).toBeVisible()
  await expect(page.getByText("Reloading configuration…", { exact: true })).toBeHidden()
  await expect(editor).toBeEmpty()
  expect(reloads).toBe(1)
})

test("/fork forks once while its request is pending, can retry a failure, and restores the prompt", async ({
  page,
}) => {
  const source = { id: "ses_fork_source", title: "Fork source" }
  const forks: string[] = []
  const answers = [Promise.withResolvers<void>(), Promise.withResolvers<void>()]

  const { editor } = await openSession(page, {
    name: "ComposerFork",
    provider: NO_PROVIDER,
    sessions: [source],
    pageMessages: pageMessagesFrom({
      [source.id]: [
        { id: "msg_fork_first", type: "user", text: "First prompt", time: { created: T0 } },
        { id: "msg_fork_second", type: "user", text: "Second prompt", time: { created: T0 + 1 } },
      ],
    }),
    onFork: async ({ body }) => {
      forks.push(String(body.before))
      await answers[forks.length - 1]?.promise

      if (forks.length === 1) return { status: 500, body: { message: "Fork failed" } }
    },
  })

  await editor.fill("/fork")
  await expect(page.locator('[data-suggestion-id="session.fork"]')).toHaveAttribute("data-active", "")
  await editor.press("Enter")

  const dialog = page.getByRole("dialog", { name: "Fork from message", exact: true })
  const search = dialog.getByRole("searchbox")
  const newest = dialog.getByRole("option", { name: /Second prompt/ })
  await expect(search).toBeFocused()

  // "Full session" leads the list; the newest prompt sits right below it. A second Enter while the fork runs sends
  // nothing.
  await expect(dialog.getByRole("option").first()).toHaveText("Full session")
  await search.press("ArrowDown")
  await expect(newest).toHaveAttribute("data-active", "")
  await search.press("Enter")
  await expect(newest).toHaveAttribute("aria-busy", "true")
  await expect(dialog.getByRole("option", { name: /First prompt/ })).toBeDisabled()
  await search.press("Enter")
  answers[0].resolve()

  await expect(page.getByText("Request failed", { exact: true })).toBeVisible()
  await expect(newest).toBeEnabled()
  await expect(newest).not.toHaveAttribute("aria-busy")
  expect(forks).toEqual(["msg_fork_second"])

  await search.press("Enter")
  await expect(newest).toHaveAttribute("aria-busy", "true")
  answers[1].resolve()

  await expectPath(page, sessionHref(`${source.id}_fork`))
  await expect(dialog).toBeHidden()
  await expect(editor).toHaveText("Second prompt")
  expect(forks).toEqual(["msg_fork_second", "msg_fork_second"])
})

test("/fork's Full session copies the whole history and opens with an empty composer", async ({ page }) => {
  const source = { id: "ses_fork_full", title: "Fork full" }
  const forks: unknown[] = []

  const { editor } = await openSession(page, {
    name: "ComposerForkFull",
    provider: NO_PROVIDER,
    sessions: [source],
    pageMessages: pageMessagesFrom({
      [source.id]: [
        { id: "msg_fork_full_first", type: "user", text: "First prompt", time: { created: T0 } },
        { id: "msg_fork_full_second", type: "user", text: "Second prompt", time: { created: T0 + 1 } },
      ],
    }),
    onFork: ({ body }) => {
      forks.push(body.before)
    },
  })

  await editor.fill("/fork")
  await expect(page.locator('[data-suggestion-id="session.fork"]')).toHaveAttribute("data-active", "")
  await editor.press("Enter")

  const dialog = page.getByRole("dialog", { name: "Fork from message", exact: true })
  const full = dialog.getByRole("option", { name: "Full session", exact: true })
  await expect(full).toHaveAttribute("data-active", "")

  // A bare Enter takes the first row, as in the TUI.
  await dialog.getByRole("searchbox").press("Enter")

  await expectPath(page, sessionHref(`${source.id}_fork`))
  await expect(dialog).toBeHidden()
  await expect(editor).toBeEmpty()
  expect(forks).toEqual([undefined])
})

const followUp = "Add follow-up, / for commands, @ for context…"

test("the shell shortcut toggles modes and keeps explicit bindings", async ({ page }) => {
  const view = await openDraft(page, {
    name: "ShellToggle",
    seed: {
      settings: {
        keybinds: { "prompt.mode.shell": "mod+alt+s", "prompt.mode.normal": "mod+alt+e" },
      },
    },
  })

  const modifier = await page.evaluate(() => (/Mac/i.test(navigator.platform) ? "Meta" : "Control"))

  const exit = page.getByRole("button", { name: /^Exit/ })

  await view.editor.fill("echo hello")
  await view.editor.press(`${modifier}+Shift+x`)
  await expect(exit).toBeVisible()
  await expect(view.editor).toHaveText("echo hello")
  await view.editor.press(`${modifier}+Shift+x`)
  await expect(exit).toHaveCount(0)
  await expect(view.editor).toHaveText("echo hello")
  await view.editor.press(`${modifier}+Shift+x`)
  await expect(exit).toBeVisible()
  await view.editor.press("Escape")
  await expect(exit).toHaveCount(0)
  await expect(view.editor).toBeFocused()
  await view.editor.press(`${modifier}+Alt+s`)
  await expect(exit).toBeVisible()
  await view.editor.press(`${modifier}+Alt+e`)
  await expect(exit).toHaveCount(0)
  await expect(view.editor).toHaveText("echo hello")
})

for (const row of [
  { state: "an idle", copy: "Ask anything, / for commands, @ for context…" },
  { state: "a running", copy: followUp, sessionStatus: { ses_placeholder: { type: "running" } } },
  {
    state: "an idle queued",
    copy: followUp,
    inbox: [
      {
        id: "inb_placeholder",
        sessionID: "ses_placeholder",
        time: { created: T0 },
        type: "user",
        payload: { text: "Queued follow-up" },
        delivery: "queue",
      },
    ],
  },
]) {
  test(`shows the placeholder for ${row.state} session and the shell example in shell mode`, async ({ page }) => {
    const { editor } = await openSession(page, {
      name: "ComposerPlaceholder",
      sessions: [{ id: "ses_placeholder", title: "Placeholder" }],
      sessionStatus: row.sessionStatus,
      inbox: row.inbox,
    })

    const scroll = page.locator('[data-component="composer-scroll"]')
    await expect(scroll).toHaveText(row.copy)
    await editor.pressSequentially("!")
    await expect(scroll).toHaveText("Enter shell command… git status")
  })
}

test("a sent shell command returns the composer to prompt mode, and ! enters shell mode again", async ({ page }) => {
  const { editor } = await openSession(page, {
    name: "ShellSend",
    sessions: [{ id: "ses_shell_send", title: "Shell send" }],
  })

  const scroll = page.locator('[data-component="composer-scroll"]')
  await expect(scroll).toHaveText("Ask anything, / for commands, @ for context…")
  await editor.pressSequentially("!")
  await expect(scroll).toHaveText("Enter shell command… git status")
  await editor.pressSequentially("git status")

  const sent = page.waitForRequest(
    (request) => request.method() === "POST" && new URL(request.url()).pathname.endsWith("/ses_shell_send/shell"),
  )

  await editor.press("Enter")
  expect((await sent).postDataJSON()).toMatchObject({ command: "git status" })
  await expect(editor).toBeEmpty()
  await expect(scroll).toHaveText("Ask anything, / for commands, @ for context…")
  await expect(page.getByRole("button", { name: /^Exit/ })).toHaveCount(0)

  // The editor reads the draft's mode, so it agrees with the draft the send reset.
  await editor.pressSequentially("!")
  await expect(scroll).toHaveText("Enter shell command… git status")
})

test("Up in a session's composer recalls every session's prompts while Session history is off", async ({ page }) => {
  const { editor } = await openSession(page, {
    name: "SharedHistory",
    sessions: [
      { id: "ses_shared_a", title: "Shared A" },
      { id: "ses_shared_b", title: "Shared B" },
    ],
  })

  await editor.fill("Sent in A")
  await editor.press("Enter")
  await expect(editor).toBeEmpty()
  await page.locator(`a[data-titlebar-tab-link][href="${sessionHref("ses_shared_b")}"]`).click()
  await expectPath(page, sessionHref("ses_shared_b"))
  await expect(editor).toBeEditable()
  await editor.press("ArrowUp")
  await expect(editor).toHaveText("Sent in A")
})

test("with Session history on, Up recalls only this session's prompts, and a new session's composer every session's", async ({
  page,
}) => {
  const prompts: string[] = []
  const created: string[] = []
  const directory = "C:/OpenCode/PromptHistory"

  const { editor } = await openSession(page, {
    name: "PromptHistory",
    sessions: [
      { id: "ses_history_a", title: "History A" },
      { id: "ses_history_b", title: "History B" },
    ],
    seed: {
      tabs: ["ses_history_a", "ses_history_b", { draft: "draft_history", directory }],
      settings: { general: { sessionHistory: true } },
    },
    onPrompt: (input) => void prompts.push(`${input.sessionID}: ${input.body.text}`),
    onSessionCreate: (body) => void created.push(String(body.id)),
  })

  const tab = (href: string) => page.locator(`a[data-titlebar-tab-link][href="${href}"]`)

  const send = async (text: string) => {
    await editor.fill(text)
    await editor.press("Enter")
    await expect(editor).toBeEmpty()
  }

  await send("Sent in A")
  await tab(sessionHref("ses_history_b")).click()
  await expectPath(page, sessionHref("ses_history_b"))
  await expect(editor).toBeEditable()
  await send("Sent in B")
  await editor.press("ArrowUp")
  await expect(editor).toHaveText("Sent in B")
  await editor.press("ArrowUp")
  await expect(editor).toHaveText("Sent in B")

  // A session that does not exist yet recalls every session's prompts.
  await tab(draftHref("draft_history")).click()
  await expectPath(page, draftHref("draft_history"))
  await expect(editor).toBeEditable()
  await editor.press("ArrowUp")
  await expect(editor).toHaveText("Sent in B")
  await editor.press("ArrowUp")
  await expect(editor).toHaveText("Sent in A")
  // A recall places its caret a frame later, which collapses a selection `fill` makes before then.
  await editor.press("ArrowDown")
  await expect(editor).toHaveText("Sent in B")
  await editor.press("ArrowDown")
  await expect(editor).toBeEmpty()

  await editor.fill("Sent in a new session")
  await editor.press("Enter")
  await expect.poll(() => created).toHaveLength(1)
  await expectPath(page, sessionHref(created[0]!))
  await expect(editor).toBeEmpty()
  await editor.press("ArrowUp")
  await expect(editor).toHaveText("Sent in a new session")
  await editor.press("ArrowUp")
  await expect(editor).toHaveText("Sent in a new session")

  await tab(sessionHref("ses_history_a")).click()
  await expectPath(page, sessionHref("ses_history_a"))
  await expect(editor).toBeEditable()
  await editor.press("ArrowUp")
  await expect(editor).toHaveText("Sent in A")
  await editor.press("ArrowUp")
  await expect(editor).toHaveText("Sent in A")
  // The first prompt of a new session is stored too, not only recalled.
  await expect.poll(() => readPromptHistory(page)).toEqual(["Sent in a new session", "Sent in B", "Sent in A"])
  expect(prompts).toEqual([
    "ses_history_a: Sent in A",
    "ses_history_b: Sent in B",
    `${created[0]}: Sent in a new session`,
  ])
})

test("a composer recalls and keeps prompts another window sends, and a recall restarts when its list changes", async ({
  page,
}) => {
  const created: string[] = []
  const directory = "C:/OpenCode/WindowHistory"

  const workspace = {
    name: "WindowHistory",
    sessions: [
      { id: "ses_window_a", title: "Window A" },
      { id: "ses_window_b", title: "Window B" },
    ],
    seed: {
      tabs: ["ses_window_a", "ses_window_b", { draft: "draft_window", directory }],
      settings: { general: { sessionHistory: true } },
    },
    onSessionCreate: (body) => void created.push(String(body.id)),
  } satisfies WorkspaceInput

  const first = await openSession(page, workspace)
  const other = await page.context().newPage()
  const second = await openSession(other, { ...workspace, sessionID: "ses_window_b" })

  for (const text of ["Sent in B", "Sent in B2"]) {
    await second.editor.fill(text)
    await second.editor.press("Enter")
    await expect(second.editor).toBeEmpty()
  }

  await expect.poll(() => readPromptHistory(other)).toEqual(["Sent in B2", "Sent in B"])
  await second.editor.press("ArrowUp")
  await expect(second.editor).toHaveText("Sent in B2")

  // A prompt sent to another session leaves this session's list, and the recall's place in it, as they were.
  await first.editor.fill("Sent in A")
  await first.editor.press("Enter")
  await expect.poll(() => readPromptHistory(page)).toEqual(["Sent in A", "Sent in B2", "Sent in B"])
  await second.editor.press("ArrowUp")
  await expect(second.editor).toHaveText("Sent in B")
  await second.editor.press("ArrowDown")
  await expect(second.editor).toHaveText("Sent in B2")
  await second.editor.press("ArrowDown")
  await expect(second.editor).toBeEmpty()

  await other.locator(`a[data-titlebar-tab-link][href="${draftHref("draft_window")}"]`).click()
  await expectPath(other, draftHref("draft_window"))
  await expect(second.editor).toBeEditable()
  await second.editor.press("ArrowUp")
  await expect(second.editor).toHaveText("Sent in A")

  // The other window's draft composer stays mounted and mid-recall while this window sends.
  await first.editor.fill("Sent in A2")
  await first.editor.press("Enter")
  await expect.poll(() => readPromptHistory(page)).toEqual(["Sent in A2", "Sent in A", "Sent in B2", "Sent in B"])
  await second.editor.press("ArrowUp")
  await expect(second.editor).toHaveText("Sent in A2")
  await second.editor.press("ArrowDown")
  await expect(second.editor).toBeEmpty()

  await second.editor.fill("Sent in C")
  await second.editor.press("Enter")
  await expect.poll(() => created).toHaveLength(1)
  await expectPath(other, sessionHref(created[0]!))
  await expect
    .poll(() => readPromptHistory(other))
    .toEqual(["Sent in C", "Sent in A2", "Sent in A", "Sent in B2", "Sent in B"])
})

test("lists each Console provider as its own section under the name the server sends", async ({ page }) => {
  // Paid, so the workspace's own OpenCode model is not listed with the free models.
  const model = (id: string, name: string) => ({
    [id]: { id, name, cost: { input: 1, output: 1 }, limit: { context: 200_000 } },
  })

  const managed = (id: string, canonical: string, name: string, models: ReturnType<typeof model>) => ({
    id,
    canonical,
    integrationID: "opencode",
    name,
    models,
  })

  await openSession(page, {
    name: "ComposerConsoleProviders",
    provider: {
      all: [
        // Names are opaque: one shaped like "<workspace> / OpenCode" says nothing about the others.
        managed("opencode", "opencode", "Foo / OpenCode", model("console-model", "Console Model")),
        managed("console-google", "google", "Foo / Google", model("managed-gemini", "Managed Gemini")),
        managed("console-openai", "openai", "xyz", model("managed-gpt", "Managed GPT")),
        { id: "google", canonical: "google", name: "Google", models: model("direct-gemini", "Direct Gemini") },
      ],
      connected: ["opencode", "console-google", "console-openai", "google"],
      default: { providerID: "opencode", modelID: "console-model" },
    },
    seed: {
      storage: {
        "opencode.global.dat:model": {
          user: [
            ["opencode", "console-model"],
            ["console-google", "managed-gemini"],
            ["console-openai", "managed-gpt"],
            ["google", "direct-gemini"],
          ].map(([providerID, modelID]) => ({ providerID, modelID, visibility: "show" })),
          recent: [],
          variant: {},
        },
      },
    },
  })

  const trigger = page.locator('[data-component="composer"] [data-action="composer-model"]')
  await trigger.click()
  const menu = page.getByRole("dialog", { name: "Select model", exact: true })
  await expect(menu.getByRole("option", { name: "Direct Gemini", exact: true })).toBeVisible()
  const headings = menu.locator('[data-slot="search-list-header"]')
  await expect(headings).toHaveText(["Foo / OpenCode", "Google", "Foo / Google", "xyz"], { useInnerText: true })
})

test("pastes into the composer from the session view but not into other inputs", async ({ page }) => {
  const prompts: unknown[] = []
  const { editor } = await openSession(page, { name: "PasteFocus", onPrompt: (input) => void prompts.push(input.body) })
  await editor.fill("hello")
  await editor.press("Enter")
  await expect.poll(() => prompts.length).toBe(1)
  const message = page.locator('[data-timeline-row="UserMessage"]')
  await message.click()
  await expect(editor).not.toBeFocused()

  await page.evaluate(() => navigator.clipboard.writeText("pasted from the timeline"))
  await page.keyboard.press("ControlOrMeta+V")
  await expect(editor).toBeFocused()
  await expect.poll(() => editor.innerText()).toBe("pasted from the timeline")

  await editor.blur()
  await page.evaluate(() => {
    const field = document.createElement("input")
    field.id = "elsewhere"
    document.body.append(field)
    field.focus()
  })
  await page.keyboard.press("ControlOrMeta+V")
  await expect(page.locator("#elsewhere")).toHaveValue("pasted from the timeline")
  await expect(page.locator("#elsewhere")).toBeFocused()
  await expect.poll(() => editor.innerText()).toBe("pasted from the timeline")
})

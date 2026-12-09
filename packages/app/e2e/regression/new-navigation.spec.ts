import { expect, test, type Page } from "@playwright/test"
import type { OpenCodeEvent } from "@opencode/client/promise"
import { session, sessionHref, tabKey } from "../utils/app"
import { mockWorkspace } from "../utils/workspace"
import { expectSessionTitle } from "../utils/waits"

const a = { id: "ses_nav_a", title: "Nav A session" }

const b = { id: "ses_nav_b", title: "Nav B session" }

const c = { id: "ses_nav_c", title: "Nav C session" }

// Newest first: A, then B, then C.
const dated = [
  { ...a, created: Date.UTC(2026, 0, 3) },
  { ...b, created: Date.UTC(2026, 0, 2) },
  { ...c, created: Date.UTC(2026, 0, 1) },
]

// The fixtures' sessions are older than the default Last 7 days, so these show every session.
const sessionsMode = (
  navigation: { rowActions?: string[]; archived?: boolean; rowDetails?: string; groupBy?: string } = {},
) => ({
  settings: {
    appearance: { tabLayout: "vertical" },
    navigation: { enabled: true, seeded: true, mode: "sessions", show: "all", ...navigation },
  },
})

async function openSettings(page: Page, tab: "Preferences" | "Experimental") {
  const mac = await page.evaluate(() => /(Mac|iPod|iPhone|iPad)/.test(navigator.platform))
  await page.keyboard.press(mac ? "Meta+," : "Control+,")
  const settings = page.getByTestId("settings-screen")
  await expect(settings).toBeVisible()
  await settings.getByRole("tab", { name: tab, exact: true }).click()

  return settings
}

async function setNewNavigation(page: Page, on: boolean) {
  const settings = await openSettings(page, "Experimental")
  const toggle = settings.getByRole("switch", { name: "New navigation", exact: true })
  await toggle.locator("..").locator('[data-slot="switch-control"]').click()
  await expect(toggle).toBeChecked({ checked: on })
  await settings.getByRole("button", { name: "Back to app", exact: true }).click()
  await expect(settings).toBeHidden()
}

test("enabling New navigation seeds the sessions list from Customize, and disabling restores it", async ({ page }) => {
  await mockWorkspace(page, {
    name: "NavCustomize",
    // Recent, so the seeded Last 7 days shows them.
    sessions: [
      { ...a, created: Date.now() - 60_000 },
      { ...b, created: Date.now() - 120_000 },
    ],
    seed: { settings: { appearance: { tabLayout: "vertical" }, general: { sidebarOrganize: "customize" } } },
  })
  await page.goto(sessionHref(a.id))
  await expectSessionTitle(page, a.title)
  const list = page.locator('[data-component="navigation-list"]')
  const viewOptions = page.getByRole("button", { name: "View options", exact: true })
  await expect(viewOptions).toBeVisible()

  await setNewNavigation(page, true)
  // Customize groups by project, so the list opens grouped by project.
  await expect(list).toBeVisible()
  await expect(list.locator('[data-section^="project:"]').getByText(b.title, { exact: true })).toBeVisible()
  await expect(list.getByRole("button", { name: "List options", exact: true })).toBeVisible()
  await expect(viewOptions).toHaveCount(0)

  // While on, the experiments it replaces are hidden; their stored values stay.
  const settings = await openSettings(page, "Experimental")
  await expect(settings.getByText("Organize vertical sidebar", { exact: true })).toHaveCount(0)
  const toggle = settings.getByRole("switch", { name: "New navigation", exact: true })
  await toggle.locator("..").locator('[data-slot="switch-control"]').click()
  await expect(toggle).not.toBeChecked()
  await expect(settings.locator('[data-action="settings-sidebar-organize"]')).toHaveText(/Customize/)
  await settings.getByRole("button", { name: "Back to app", exact: true }).click()
  await expect(list).toHaveCount(0)
  await expect(viewOptions).toBeVisible()
})

test("enabling New navigation from top tabs seeds top tabs", async ({ page }) => {
  await mockWorkspace(page, { name: "NavTop", sessions: [a, b] })
  await page.goto(sessionHref(a.id))
  await expectSessionTitle(page, a.title)
  const titlebar = page.locator('[data-slot="titlebar-v2"]')
  await expect(titlebar.locator("[data-titlebar-tab-title]")).toHaveText([a.title, b.title])

  await setNewNavigation(page, true)
  const tabs = titlebar.locator('[data-component="navigation-tabs"][data-position="top"]')
  await expect(tabs).toBeVisible()
  await expect(tabs.locator("[data-titlebar-tab-title]")).toHaveText([a.title, b.title])
  await expect(page.locator('[data-component="navigation-list"]')).toHaveCount(0)

  const settings = await openSettings(page, "Preferences")
  const mode = settings.locator('[data-action="settings-navigation-mode"]')
  await expect(mode.getByRole("radio", { name: "Tabs", exact: true })).toBeChecked()
  await expect(settings.locator('[data-action="settings-navigation-show"]')).toHaveCount(0)
  await expect(settings.locator('[data-action="settings-navigation-tab-position"]')).toHaveText(/Top/)
})

test("tab shortcuts work in New navigation's top tabs while a session is pinned", async ({ page }) => {
  await mockWorkspace(page, { name: "NavPinned", sessions: [a, b, c], seed: { tabs: [a.id, b.id, c.id] } })
  await page.goto(sessionHref(a.id))
  await expectSessionTitle(page, a.title)
  await setNewNavigation(page, true)
  const tabs = page.locator('[data-slot="titlebar-v2"] [data-component="navigation-tabs"][data-position="top"]')
  await tabs
    .locator(`a[href="${sessionHref(c.id)}"]`)
    .first()
    .click({ button: "right" })
  await page.getByRole("menuitem", { name: "Pin", exact: true }).click()
  await expect(page.getByRole("menuitem", { name: "Pin", exact: true })).toBeHidden()
  await page.getByRole("textbox", { name: "Prompt", exact: true }).click()

  // Pinned sessions are numbered first.
  await page.keyboard.press("ControlOrMeta+3")
  await expectSessionTitle(page, b.title)
  await page.keyboard.press("ControlOrMeta+1")
  await expectSessionTitle(page, c.title)
  await page.keyboard.press("ControlOrMeta+Alt+ArrowRight")
  await expectSessionTitle(page, a.title)
})

test("Group by Status lists a session waiting on you under Needs you first", async ({ page }) => {
  await mockWorkspace(page, {
    name: "NavStatus",
    sessions: [
      { ...a, created: Date.UTC(2026, 0, 2) },
      { ...b, created: Date.UTC(2026, 0, 1) },
    ],
    sessionPermissions: {
      [b.id]: [{ id: "permission-nav-b", sessionID: b.id, action: "shell", resources: ["ls"], metadata: {}, save: [] }],
    },
    seed: {
      settings: {
        appearance: { tabLayout: "vertical" },
        navigation: { enabled: true, seeded: true, mode: "sessions", groupBy: "status" },
      },
    },
  })
  await page.goto(sessionHref(a.id))
  await expectSessionTitle(page, a.title)
  const list = page.locator('[data-component="navigation-list"]')
  const sections = list.locator("[data-section]")
  const attention = list.locator('[data-section="status:attention"]')
  await expect(attention.getByText("Needs you", { exact: true })).toBeVisible()
  await expect(attention.locator('[data-slot="navigation-row"]')).toHaveCount(1)
  await expect(attention.getByText(b.title, { exact: true })).toBeVisible()
  await expect(sections.first()).toHaveAttribute("data-section", "status:attention")
  await expect(list.locator('[data-section="status:recent"]').getByText(a.title, { exact: true })).toBeVisible()
})

test("Detailed rows show the branch of a folder whose sessions were never opened", async ({ page }) => {
  const other = { id: "ses_nav_other", title: "Nav other folder", directory: "C:/OpenCode/NavOther" }

  await mockWorkspace(page, {
    name: "NavBranches",
    sessions: [
      { ...a, created: Date.UTC(2026, 0, 2) },
      { ...other, created: Date.UTC(2026, 0, 1) },
    ],
    vcs: (directory) =>
      directory.endsWith("NavOther")
        ? { current: "other-branch", default: "main" }
        : { current: "main", default: "main" },
    seed: sessionsMode({ rowDetails: "detailed" }),
  })
  await page.goto(sessionHref(a.id))
  await expectSessionTitle(page, a.title)
  const row = page.locator('[data-component="navigation-list"] [data-slot="navigation-row"]', { hasText: other.title })
  await expect(row.getByText("other-branch", { exact: true })).toBeVisible()
})

test("Group by Server with one server shows a flat list and drops Server from Group by", async ({ page }) => {
  await mockWorkspace(page, {
    name: "NavOneServer",
    sessions: dated,
    seed: sessionsMode({ groupBy: "server" }),
  })
  await page.goto(sessionHref(a.id))
  await expectSessionTitle(page, a.title)
  const list = page.locator('[data-component="navigation-list"]')
  await expect(list.locator('[data-slot="navigation-row"]')).toHaveCount(3)
  await expect(list.locator('[data-section^="server:"]')).toHaveCount(0)
  await expect(list.locator('[data-slot="navigation-section-header"]')).toHaveCount(0)

  await list.locator('[data-action="navigation-view"]').click()
  const groupBy = page.locator('[data-action="navigation-view-groupBy"]')
  await expect(groupBy).toContainText("Don't group")
  await groupBy.click()
  await expect(page.getByRole("menuitemradio", { name: "Project", exact: true })).toBeVisible()
  await expect(page.getByRole("menuitemradio", { name: "Server", exact: true })).toHaveCount(0)
})

test("archiving from the row action selects the next row and lists the session under Archived", async ({ page }) => {
  await mockWorkspace(page, {
    name: "NavArchive",
    sessions: dated,
    seed: sessionsMode({ rowActions: ["archive"], archived: true }),
  })
  await page.goto(sessionHref(a.id))
  await expectSessionTitle(page, a.title)
  const list = page.locator('[data-component="navigation-list"]')
  const row = (title: string) => list.locator('[data-slot="navigation-row"]').filter({ hasText: title })
  await expect(row(a.title)).toHaveAttribute("data-selected", "")

  await row(a.title).hover()
  await row(a.title).getByRole("button", { name: "Archive", exact: true }).click()
  await expectSessionTitle(page, b.title)
  await expect(row(b.title)).toHaveAttribute("data-selected", "")
  const archived = list.locator('[data-section="archived"]')
  await expect(archived.getByText(a.title, { exact: true })).toBeVisible()
  await expect(row(a.title)).toHaveAttribute("data-archived", "")
  await expect(page.locator('[data-slot="navigation-announcer"]')).toHaveText(`Archived ${a.title}.`)
})

test("Hide until reply removes the row and a reply brings it back unread", async ({ page }) => {
  const workspace = await mockWorkspace(page, {
    name: "NavHide",
    sessions: dated,
    seed: sessionsMode({ rowActions: ["hideUntilReply"] }),
  })

  await page.goto(sessionHref(b.id))
  await expectSessionTitle(page, b.title)
  const list = page.locator('[data-component="navigation-list"]')
  const row = (title: string) => list.locator('[data-slot="navigation-row"]').filter({ hasText: title })
  await expect(row(b.title)).toHaveAttribute("data-selected", "")

  await row(b.title).hover()
  await row(b.title).getByRole("button", { name: "Hide until reply", exact: true }).click()
  await expect(row(b.title)).toHaveCount(0)
  await expectSessionTitle(page, c.title)
  await expect(row(c.title)).toHaveAttribute("data-selected", "")

  // The agent replies: the run ends after the hide, and the session reloads with its new idle time.
  const replied = Date.now() + 60_000
  const session = workspace.sessions.find((item) => item.id === b.id)

  if (!session) throw new Error("missing session")
  Object.assign(session, { time: { ...session.time, updated: replied, idle: replied } })
  await workspace.push([
    {
      id: "evt_nav_hide_reply",
      created: replied,
      type: "session.execution.succeeded",
      location: { directory: workspace.directory },
      durable: { aggregateID: b.id, seq: 1, version: 1 },
      data: { sessionID: b.id },
    } satisfies Extract<OpenCodeEvent, { type: "session.execution.succeeded" }>,
  ])
  await expect(row(b.title)).toHaveAttribute("data-status", "unread")
})

test("a Custom row layout from the layout editor persists across reload", async ({ page }) => {
  await mockWorkspace(page, { name: "NavLayout", sessions: dated, seed: sessionsMode({ rowDetails: "detailed" }) })
  await page.goto(sessionHref(a.id))
  await expectSessionTitle(page, a.title)
  const list = page.locator('[data-component="navigation-list"]')
  const lines = list.locator('[data-slot="navigation-row"]').first().locator('[data-slot="navigation-row-lines"]')
  await expect(lines).toHaveAttribute("data-lines", "2")

  const settings = await openSettings(page, "Preferences")
  const details = settings.locator('[data-action="settings-navigation-row-details"]')
  const edit = settings.locator('[data-action="settings-navigation-edit-layout"]')
  const dialog = page.getByRole("dialog", { name: "Row layout" })
  const editor = dialog.locator('[data-component="navigation-layout-editor"]')
  await expect(edit).toHaveCount(0)

  // Cancelling the first Custom keeps Detailed.
  await details.click()
  await page.getByRole("option", { name: "Custom", exact: true }).click()
  await expect(editor).toBeVisible()
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click()
  await expect(dialog).toHaveCount(0)
  await expect(details).toHaveText(/Detailed/)
  await expect(edit).toHaveCount(0)

  await details.click()
  await page.getByRole("option", { name: "Custom", exact: true }).click()
  await expect(editor).toBeVisible()

  for (const item of ["Project name", "Branch", "Server"]) {
    await editor.getByRole("button", { name: `${item} options`, exact: true }).click()
    await page.getByRole("menuitem", { name: "Move to Hidden", exact: true }).click()
    await expect(editor.locator('[data-lane="hidden"]').getByText(item, { exact: true })).toBeVisible()
  }

  await expect(details).toHaveText(/Detailed/)
  await dialog.getByRole("button", { name: "Done", exact: true }).click()
  await expect(dialog).toHaveCount(0)
  await expect(details).toHaveText(/Custom/)

  // Edit layout reopens the saved layout.
  await edit.click()
  await expect(editor.locator('[data-lane="hidden"]').getByText("Branch", { exact: true })).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(dialog).toHaveCount(0)
  await settings.getByRole("button", { name: "Back to app", exact: true }).click()
  await expect(lines).toHaveAttribute("data-lines", "1")

  await page.reload()
  await expectSessionTitle(page, a.title)
  await expect(list).toHaveAttribute("data-details", "detailed")
  await expect(lines).toHaveAttribute("data-lines", "1")
  const reopened = await openSettings(page, "Preferences")
  await expect(reopened.locator('[data-action="settings-navigation-row-details"]')).toHaveText(/Custom/)
})

test("the first enable moves an old manual tab group into a Manual group", async ({ page }) => {
  await mockWorkspace(page, {
    name: "NavMigrate",
    sessions: dated,
    seed: {
      settings: { appearance: { tabLayout: "vertical" } },
      storage: {
        "opencode.window.browser.dat:tabs.groups": {
          mode: "none",
          collapsed: {},
          overrides: {},
          manualGroups: [{ id: "grp_nav_old", name: "Old group", color: "blue" }],
          manualAssignments: { [tabKey(a.id)]: "grp_nav_old", [tabKey(c.id)]: "grp_nav_old" },
        },
      },
    },
  })
  await page.goto(sessionHref(a.id))
  await expectSessionTitle(page, a.title)

  await setNewNavigation(page, true)
  // The plain vertical sidebar seeds side tabs, which always group by hand.
  const tabs = page.locator('[data-component="navigation-tabs"]')
  const titles = tabs.locator("[data-titlebar-tab-title]")
  await expect(tabs.locator('[data-slot="tab-group-name"]')).toHaveText(["Old group"])
  await expect(titles.filter({ hasText: c.title })).toBeVisible()
  // Collapsing the group hides C, which moved into it, and leaves B, which did not.
  await tabs.locator('[data-group-key="group:grp_nav_old"]').getByRole("button").first().click()
  await expect(titles.filter({ hasText: c.title })).toHaveCount(0)
  await expect(titles.filter({ hasText: b.title })).toBeVisible()

  // The migrated store is the one the tabs write: reloading keeps it.
  await page.reload()
  await expectSessionTitle(page, a.title)
  await expect(tabs.locator('[data-slot="tab-group-name"]')).toHaveText(["Old group"])
})

test("Show is a time window: a stored count reads as Last 7 days, and All lists everything", async ({ page }) => {
  const day = 24 * 60 * 60 * 1000

  // Two days apart from now: 0, 2, 4 and 6 days old fall inside Last 7 days, 8, 10 and 12 don't.
  const sessions = Array.from({ length: 7 }, (_, index) => ({
    id: `ses_nav_show_${index}`,
    title: `Nav show ${index}`,
    created: Date.now() - index * 2 * day,
  }))

  await mockWorkspace(page, {
    name: "NavShow",
    sessions,
    seed: {
      settings: {
        appearance: { tabLayout: "vertical" },
        navigation: { enabled: true, seeded: true, mode: "sessions", groupBy: "project", show: "5" },
      },
    },
  })
  await page.goto(sessionHref(sessions[0].id))
  await expectSessionTitle(page, sessions[0].title)
  const rows = page.locator('[data-component="navigation-list"] [data-slot="navigation-row"]')
  await expect(rows).toHaveCount(4)

  const settings = await openSettings(page, "Preferences")
  await expect(settings.locator('[data-action="settings-navigation-show"]')).toHaveText(/Last 7 days/)
  await settings.locator('[data-action="settings-navigation-show"]').click()
  await page.getByRole("option", { name: "All", exact: true }).click()
  await settings.getByRole("button", { name: "Back to app", exact: true }).click()
  await expect(rows).toHaveCount(7)
})

test("Sessions search lives on All sessions, which opens Home with its search field focused", async ({ page }) => {
  await mockWorkspace(page, { name: "NavHomeSearch", sessions: dated, seed: sessionsMode() })
  await page.goto(sessionHref(a.id))
  await expectSessionTitle(page, a.title)
  const list = page.locator('[data-component="navigation-list"]')
  await expect(list.locator('[data-action="navigation-search"]')).toHaveCount(0)

  await page.locator('[data-action="vertical-tabs-home"]').filter({ hasText: "All sessions" }).click()
  await expect(page.locator('[data-slot="home-session-search-field"] input')).toBeFocused()
  // Home picks the project from the search field instead of its project column.
  await expect(page.getByRole("button", { name: "Projects", exact: true })).toBeVisible()
  await expect(page.locator('[data-component="home-project-row"]')).toHaveCount(0)
})

// What the tab tools (`tools.opencode.tab.open`, `tab.close`, `session.create`) send every client through the
// `opencode.tabs` RPC, and the answers the window sends back.
const tabRequest = (
  directory: string,
  name: "open" | "close",
  data: { requestID: string; sessionID: string; focus?: boolean },
): Extract<OpenCodeEvent, { type: `rpc.${string}` }> => ({
  id: `evt_tabs_${name}_${data.requestID}`,
  created: Date.now(),
  type: `rpc.opencode.tabs.${name}`,
  location: { directory },
  data,
})

for (const position of ["side", "top"] as const)
  test(`the tab tools open, focus and close a session's tab in New navigation's ${position} tabs`, async ({ page }) => {
    const answers: { method: string; input: unknown; directory: string }[] = []

    const workspace = await mockWorkspace(page, {
      name: `NavToolTabs${position}`,
      sessions: dated,
      seed: {
        tabs: [a.id],
        settings: {
          appearance: { tabLayout: position === "top" ? "horizontal" : "vertical" },
          navigation: { enabled: true, seeded: true, mode: "tabs", tabPosition: position },
        },
      },
      onTabAnswer: (answer) => void answers.push(answer),
    })

    await page.goto(sessionHref(a.id))
    await expectSessionTitle(page, a.title)
    const tabs = page.locator(`[data-component="navigation-tabs"][data-position="${position}"]`)
    const tab = (id: string) => tabs.locator(`a[href="${sessionHref(id)}"]`)
    await expect(tab(a.id)).toBeVisible()
    await expect(tab(b.id)).toHaveCount(0)

    // In the background: B gets a tab, and A stays on screen.
    await workspace.push([tabRequest(workspace.directory, "open", { requestID: "bg", sessionID: b.id, focus: false })])
    await expect(tab(b.id)).toBeVisible()
    await expect
      .poll(() => answers)
      .toEqual([{ method: "opened", input: { requestID: "bg" }, directory: workspace.directory }])
    await expectSessionTitle(page, a.title)

    // Focused: C gets a tab and shows.
    await workspace.push([tabRequest(workspace.directory, "open", { requestID: "fg", sessionID: c.id, focus: true })])
    await expectSessionTitle(page, c.title)
    await expect(tab(c.id)).toBeVisible()
    await expect.poll(() => answers.map((answer) => answer.input)).toEqual([{ requestID: "bg" }, { requestID: "fg" }])

    // Closing B's tab leaves the others.
    await workspace.push([tabRequest(workspace.directory, "close", { requestID: "close", sessionID: b.id })])
    await expect(tab(b.id)).toHaveCount(0)
    await expect(tab(a.id)).toBeVisible()
    await expect(tab(c.id)).toBeVisible()
    await expect
      .poll(() => answers.at(-1))
      .toEqual({
        method: "closed",
        input: { requestID: "close" },
        directory: workspace.directory,
      })
  })

for (const groupBy of ["none", "project", "status"] as const)
  test(`a session the tools create shows in New navigation's sessions list grouped by ${groupBy}`, async ({ page }) => {
    const answers: { method: string; input: unknown }[] = []

    const workspace = await mockWorkspace(page, {
      name: `NavToolCreate${groupBy}`,
      sessions: dated,
      seed: { ...sessionsMode({ groupBy }), tabs: [a.id] },
      onTabAnswer: (answer) => void answers.push(answer),
    })

    await page.goto(sessionHref(a.id))
    await expectSessionTitle(page, a.title)
    const list = page.locator('[data-component="navigation-list"]')
    const row = (title: string) => list.locator('[data-slot="navigation-row"]', { hasText: title })
    await expect(row(c.title)).toBeVisible()

    // `session.create` creates the session, then asks for its tab in the background.
    const created = session({
      id: "ses_nav_created",
      title: "Created by an agent",
      directory: workspace.directory,
      projectID: workspace.projectID,
      created: Date.now(),
    })

    workspace.sessions.push(created)
    await workspace.push([
      {
        id: "evt_nav_tool_created",
        created: Date.now(),
        type: "session.created",
        location: { directory: workspace.directory },
        durable: { aggregateID: created.id, seq: 1, version: 1 },
        data: {
          sessionID: created.id,
          projectID: workspace.projectID,
          location: { directory: workspace.directory },
          slug: created.slug,
          version: created.version,
        },
      } satisfies Extract<OpenCodeEvent, { type: "session.created" }>,
      tabRequest(workspace.directory, "open", { requestID: "create", sessionID: created.id, focus: false }),
    ])
    await expect(row("Created by an agent")).toBeVisible()
    await expect.poll(() => answers.map((answer) => answer.input)).toEqual([{ requestID: "create" }])
    // It opened in the background: A is still the selected row.
    await expectSessionTitle(page, a.title)
    await expect(row(a.title)).toHaveAttribute("data-selected", "")
  })

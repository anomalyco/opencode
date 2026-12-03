import { expect, test, type Page } from "@playwright/test"
import { sessionHref } from "../utils/app"
import { mockWorkspace } from "../utils/workspace"
import { expectSessionTitle } from "../utils/waits"

const a = { id: "ses_nav_a", title: "Nav A session" }

const b = { id: "ses_nav_b", title: "Nav B session" }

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
    sessions: [a, b],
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
  await expect(list.getByRole("button", { name: "Customize sessions", exact: true })).toBeVisible()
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
  await expect(settings.locator('[data-action="settings-navigation-tab-position"]')).toHaveText(/Top/)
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

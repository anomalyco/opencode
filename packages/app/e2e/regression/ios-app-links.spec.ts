import { expect, test } from "@playwright/test"
import { seed, SERVER } from "../utils/app"
import { mockWorkspace } from "../utils/workspace"

test.use({ serviceWorkers: "block" })

test("iOS tip toast opens the QR code dialog", async ({ page }) => {
  const now = Date.UTC(2026, 10, 28, 12, 0, 0)
  await page.clock.install({ time: now })

  const workspace = await mockWorkspace(page, { name: "opencode", sessions: [] })
  await seed(page, {
    usedProjects: { local: [workspace.projectID] },
    storage: {
      "opencode.global.dat:tips.queue": {
        current: "",
        shownAt: 0,
        dismissed: [],
        dismissedAt: 0,
        firstSeen: now - 2 * 60 * 60 * 1000,
      },
    },
  })

  await page.goto("/")
  await expect(page.getByRole("complementary", { name: "Projects" })).toBeVisible()

  await page.clock.fastForward(2 * 60 * 1000 + 500)

  await expect(page.getByText("OpenCode for iOS", { exact: true })).toBeVisible()
  const cta = page.getByRole("button", { name: "Get the app", exact: true })
  await expect(cta).toBeVisible()
  await cta.click()

  const dialog = page.getByRole("dialog", { name: "OpenCode for iOS" })
  await expect(dialog).toBeVisible()
  await expect(dialog.getByRole("img", { name: "QR code for OpenCode on the App Store" })).toBeVisible()
  await expect(dialog.getByRole("button", { name: "Copy link", exact: true })).toBeVisible()
  await expect(dialog.getByRole("button", { name: "Open App Store", exact: true })).toBeVisible()
})

test("Settings About links to OpenCode for iOS and opens the QR code dialog", async ({ page }) => {
  const workspace = await mockWorkspace(page, { name: "opencode", sessions: [] })
  await seed(page, {
    usedProjects: { local: [workspace.projectID] },
  })

  await page.goto("/")
  await page
    .getByRole("complementary", { name: "Projects" })
    .getByRole("button", { name: "Settings", exact: true })
    .click()
  await page.getByRole("tab", { name: "About", exact: true }).click()

  const iosLink = page.getByRole("button", { name: "OpenCode for iOS", exact: true })
  await expect(iosLink).toBeVisible()
  await iosLink.click()

  const dialog = page.getByRole("dialog", { name: "OpenCode for iOS" })
  await expect(dialog).toBeVisible()
  await expect(dialog.getByRole("img", { name: "QR code for OpenCode on the App Store" })).toBeVisible()
})

test("Help menu includes Get OpenCode for iOS and opens the QR code dialog", async ({ page }) => {
  await mockWorkspace(page, { name: "opencode", sessions: [] })
  await page.goto(`/e2e/utils/windows-menu.html?${new URLSearchParams({ server: SERVER })}`)

  await page.getByRole("button", { name: "OpenCode menu", exact: true }).click()
  await page.getByRole("menuitem", { name: "Help", exact: true }).click()

  const iosItem = page.getByRole("menuitem", { name: "Get OpenCode for iOS", exact: true })
  await expect(iosItem).toBeVisible()
  await iosItem.click()

  const dialog = page.getByRole("dialog", { name: "OpenCode for iOS" })
  await expect(dialog).toBeVisible()
  await expect(dialog.getByRole("img", { name: "QR code for OpenCode on the App Store" })).toBeVisible()
})

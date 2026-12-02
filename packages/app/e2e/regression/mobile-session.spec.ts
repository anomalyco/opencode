import { expect, test, type Locator, type Page } from "@playwright/test"
import { seed, sessionHref, type SeedInput } from "../utils/app"
import { browseFiles, openFileLauncher } from "../utils/side-panel"
import { fixture, mockStressTimeline } from "../utils/session-fixture"
import { fileNode, mockWorkspace } from "../utils/workspace"

// The source and target sessions; the child session is not a home row.
const rows = 2

async function openStress(page: Page, extra: SeedInput = {}) {
  await seed(page, {
    usedProjects: { local: [fixture.project.id] },
    tabs: [fixture.sourceID, fixture.targetID],
    ...extra,
  })
}

for (const position of ["top", "bottom"] as const) {
  test(`mobile session tabs switch views and work with ${position} navigation`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await mockStressTimeline(page, { fileList: () => [] })
    await openStress(page, {
      settings: { general: { mobileTitlebarPosition: position } },
    })
    await page.goto(sessionHref(fixture.targetID))

    const tabs = page.getByRole("tablist", { name: "Session view", exact: true })
    const navigation = page.locator('[data-slot="session-mobile-view-navigation"]')
    const more = tabs.getByRole("tab", { name: "More...", exact: true })
    const views = page.getByRole("dialog", { name: "More options", exact: true })
    const picker = tabs.getByRole("tab", { selected: true })

    const message = page.locator(
      `[data-timeline-row="UserMessage"][data-message-id="${fixture.expected.targetMessageIDs.at(-1)}"]`,
    )

    const composer = page.getByRole("textbox", { name: "Prompt", exact: true })
    await expect(picker).toHaveText("Session")
    await expect(navigation).toHaveCount(1)
    await expect(message).toBeVisible()
    await expect(composer).toBeVisible()
    await expect(tabs.getByRole("tab")).toHaveText(["Session", "Changes", "More..."])
    await expect(tabs).toHaveCSS("padding-left", "0px")
    await expect(tabs).toHaveCSS("padding-right", "0px")

    if (position === "top") {
      const titlebar = page.locator('[data-slot="titlebar-v2"]')
      await expect(titlebar).toHaveCSS("padding-top", "8px")
      await expect(titlebar).toHaveCSS("height", "36px")
    }

    await expect
      .poll(async () => {
        const bounds = await navigation.boundingBox()

        return !!bounds && bounds.x >= 1 && bounds.x <= 2 && bounds.width >= 386 && bounds.width <= 388
      })
      .toBe(true)
    await expect
      .poll(async () => {
        const bar = await tabs.boundingBox()
        const input = await composer.boundingBox()
        const dock = await page.locator('[data-component="session-composer-dock"]').boundingBox()
        const panel = await page.locator('[data-slot="session-chat-panel"]').boundingBox()

        if (!bar || !input || !dock || !panel) return false

        if (position === "bottom")
          return bar.y >= dock.y + dock.height && Math.abs(bar.y + bar.height - panel.y - panel.height) <= 1

        return Math.abs(bar.y - panel.y) <= 1 && bar.y + bar.height <= input.y
      })
      .toBe(true)
    await expect(page.locator("[data-session-title]")).toHaveCount(0)
    await expect(page.locator('[data-slot="mobile-tabs-trigger"]')).toContainText(fixture.expected.targetTitle)
    await page.getByRole("button", { name: "Tabs", exact: true }).click()
    const drawer = page.getByRole("dialog", { name: "Tabs", exact: true })
    await expect(drawer).toHaveAttribute("data-open", "")
    await expect(drawer).not.toHaveAttribute("data-transitioning")
    await expect(drawer.getByRole("button", { name: "Settings", exact: true })).toBeInViewport()
    await drawer.getByRole("button", { name: "Settings", exact: true }).click()
    await expect(page.getByTestId("settings-screen")).toBeVisible()
    await page.getByRole("button", { name: "Back to app", exact: true }).click()
    await page.getByRole("button", { name: "Tabs", exact: true }).click()
    await expect(drawer).not.toHaveAttribute("data-transitioning")
    await expect(drawer.getByRole("button", { name: "Settings", exact: true })).toBeInViewport()
    await page.keyboard.press("Escape")
    await expect(drawer).toBeHidden()

    await more.click()
    await expect(views).toBeVisible()
    await expect(more).toHaveAttribute("aria-expanded", "true")

    for (const name of ["Files", "Terminal", "Usage", "Session details"])
      await expect(views.getByRole("button", { name, exact: true })).toBeVisible()
    await expect(views).not.toHaveAttribute("data-transitioning")
    await page.keyboard.press("Escape")
    await expect(views).toBeHidden()
    await expect(more).toHaveAttribute("aria-expanded", "false")
    await expect(more).toBeFocused()
    await expect(picker).toHaveText("Session")
    await more.press("Enter")
    await views.getByRole("button", { name: "Usage", exact: true }).click()
    await expect(views).toBeHidden()
    await expect(picker).toHaveText("More...")
    await expect(page.getByText("Total Cost", { exact: true })).toBeVisible()
    const usage = page.locator('[data-slot="session-usage-content"]')
    await expect(usage).toHaveCSS("padding-top", "16px")
    await expect(usage).toHaveCSS("padding-inline-start", "16px")
    await expect(usage).toHaveCSS("padding-inline-end", "16px")
    await expect(composer).toBeHidden()

    await more.click()
    await expect(views.getByRole("button", { name: "Usage", exact: true })).toHaveAttribute("aria-pressed", "true")
    await expect(views.getByRole("button", { name: "Status", exact: true })).toHaveCount(0)
    await views.evaluate((element) => element.setAttribute("data-drawer-probe", "single"))
    await views.getByRole("button", { name: "Session details", exact: true }).click()
    const details = page.getByRole("dialog", { name: "Session details", exact: true })
    await expect(details).toHaveAttribute("data-drawer-probe", "single")
    await expect(page.getByRole("dialog")).toHaveCount(1)
    await expect(page.locator('[data-slot="mobile-drawer-overlay"]')).toHaveCount(1)
    await expect(details.locator('[data-slot="mobile-panel-header"]')).toHaveCount(0)
    await expect(details.getByRole("button", { name: "Close", exact: true })).toHaveCount(0)
    await expect(details.getByRole("heading", { name: "Session details", exact: true })).toHaveCSS("width", "1px")
    await expect(details.getByRole("button", { name: "Local repository", exact: true })).toHaveCount(0)
    await expect(details.getByRole("button", { name: "No changes", exact: true })).toHaveCount(0)
    await expect(details.getByRole("button", { name: "MCP", exact: true })).toBeVisible()
    await page.locator('[data-slot="mobile-drawer-overlay"]').click({ position: { x: 10, y: 10 } })
    await expect(details).toBeHidden()
    await expect(more).toBeFocused()
    await more.click()
    await views.getByRole("button", { name: "Session details", exact: true }).click()
    await expect(details.getByRole("heading", { name: "Extensions", exact: true })).toBeVisible()
    await expect(details).not.toHaveAttribute("data-transitioning")
    await page.keyboard.press("Escape")
    await expect(details).toBeHidden()
    await expect(more).toBeFocused()
    await tabs.getByRole("tab", { name: "Session", exact: true }).click()
    await page.locator('[data-slot="session-location-bar"] [data-slot="session-location-trigger"]').click()
    const projectMenu = page.locator('[data-slot="session-location-card"]')
    await projectMenu.getByRole("menuitem", { name: "No changes", exact: true }).click()
    await expect(projectMenu).toBeHidden()
    await expect(picker).toHaveText("Changes")
    await expect(page.getByText("No uncommitted changes yet", { exact: true })).toBeVisible()
    await expect(page.locator('[data-slot="session-review-header"]')).toHaveCSS("height", "40px")
    await expect(page.locator('[data-slot="session-review-header"]')).toHaveCSS("padding-left", "8px")
    await expect(composer).toBeHidden()

    await more.click()
    await views.getByRole("button", { name: "Files", exact: true }).click()
    await expect(views).toBeHidden()
    await expect(picker).toHaveText("More...")
    await expect(page.getByRole("combobox", { name: "Filter files", exact: true })).toBeVisible()
    await expect(composer).toBeHidden()

    await more.click()
    await expect(views.getByRole("button", { name: "Files", exact: true })).toHaveAttribute("aria-pressed", "true")
    await page.keyboard.press("Escape")
    await expect(views).toBeHidden()
    await tabs.getByRole("tab", { name: "Session", exact: true }).click()
    await expect(message).toBeVisible()

    // The view resets to Session whenever the routed session changes, including through Home.
    const trigger = page.locator('[data-slot="mobile-tabs-trigger"]')

    const openTabs = async () => {
      await trigger.click()
      await expect(drawer).not.toHaveAttribute("data-transitioning")
    }

    const openTab = async (title: string) => {
      await openTabs()
      await drawer.locator('[data-slot="tab-link"]').filter({ hasText: title }).click()
      await expect(drawer).toBeHidden()
      await expect(trigger).toContainText(title)
    }

    await more.click()
    await views.getByRole("button", { name: "Usage", exact: true }).click()
    await expect(page.getByText("Total Cost", { exact: true })).toBeVisible()
    await openTab(fixture.expected.sourceTitle)
    await expect(picker).toHaveText("Session")
    await more.click()
    await views.getByRole("button", { name: "Files", exact: true }).click()
    await expect(picker).toHaveText("More...")
    await openTab(fixture.expected.targetTitle)
    await expect(picker).toHaveText("Session")
    await openTab(fixture.expected.sourceTitle)
    await expect(picker).toHaveText("Session")
    await more.click()
    await views.getByRole("button", { name: "Files", exact: true }).click()
    await expect(picker).toHaveText("More...")
    await openTabs()
    await drawer.getByRole("button", { name: "Home", exact: true }).click()
    await expect(page).toHaveURL("/")
    await expect(drawer).toBeHidden()
    await openTab(fixture.expected.sourceTitle)
    await expect(picker).toHaveText("Session")

    await page.setViewportSize({ width: 1280, height: 900 })
    await expect(picker).toBeHidden()
    await expect(page.locator("[data-session-title]")).toBeVisible()
  })
}

test("the project menu's changes row switches the view and keeps the side tabs", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 })
  await mockStressTimeline(page, {
    fileList: (path) => (path ? [] : [fileNode(fixture.directory, "README.md")]),
    fileContent: (path) => ({ type: "text", content: `contents:${path}` }),
  })
  await openStress(page)
  await page.goto(sessionHref(fixture.targetID))

  // One click previews the file in place of the Open file tab.
  const panel = page.locator("#review-panel")
  const readme = panel.getByRole("tab", { name: "README.md", exact: true })
  await page.getByRole("button", { name: "Toggle review", exact: true }).click()
  await openFileLauncher(panel)
  await panel.getByRole("treeitem", { name: "README.md", exact: true }).click()
  await expect(readme).toHaveAttribute("aria-selected", "true")
  await expect(panel.getByRole("tab", { name: "Open file", exact: true })).toHaveCount(0)

  await page.setViewportSize({ width: 390, height: 844 })
  const tabs = page.getByRole("tablist", { name: "Session view", exact: true })
  const more = tabs.getByRole("tab", { name: "More...", exact: true })
  const views = page.getByRole("dialog", { name: "More options", exact: true })
  await page.locator('[data-slot="session-location-bar"] [data-slot="session-location-trigger"]').click()
  const projectMenu = page.locator('[data-slot="session-location-card"]')
  await projectMenu.getByRole("menuitem", { name: "No changes", exact: true }).click()
  await expect(projectMenu).toBeHidden()
  await expect(tabs.getByRole("tab", { selected: true })).toHaveText("Changes")
  await more.click()
  await views.getByRole("button", { name: "Files", exact: true }).click()
  await expect(
    page.getByRole("tablist", { name: "Open files", exact: true }).getByRole("tab", { name: "README.md", exact: true }),
  ).toHaveAttribute("aria-selected", "true")

  await page.setViewportSize({ width: 1280, height: 900 })
  await expect(readme).toHaveAttribute("aria-selected", "true")

  // After a reload forgets the preview, a stored Open file tab is still the slot a narrow-screen file open replaces.
  const launcher = panel.getByRole("tab", { name: "Open file", exact: true })
  await browseFiles(page)
  await expect(launcher).toHaveAttribute("aria-selected", "true")
  // The launcher opens beside the preview; closing the file leaves only the launcher stored.
  await readme.click({ button: "middle" })
  await expect(readme).toHaveCount(0)
  await expect(launcher).toHaveAttribute("aria-selected", "true")
  await page.reload()
  await expect(launcher).toHaveAttribute("aria-selected", "true")
  await page.setViewportSize({ width: 390, height: 844 })
  await more.click()
  await views.getByRole("button", { name: "Files", exact: true }).click()
  const files = page.locator('[data-slot="session-mobile-files"]')
  await files.getByRole("treeitem", { name: "README.md", exact: true }).click()
  await expect(files.getByText("contents:README.md", { exact: true })).toBeVisible()
  await page.setViewportSize({ width: 1280, height: 900 })
  await expect(readme).toHaveAttribute("aria-selected", "true")
  await expect(launcher).toHaveCount(0)
})

test("a narrow-screen palette pick keeps the view, and the side region shows the file when wide", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await mockStressTimeline(page, {
    fileList: (path) => (path ? [] : [fileNode(fixture.directory, "README.md")]),
    fileContent: (path) => ({ type: "text", content: `contents:${path}` }),
    findFiles: ({ query }) => ("README.md".includes(query) ? [fileNode(fixture.directory, "README.md")] : []),
    persistentPty: {},
  })
  await openStress(page)
  await page.goto(sessionHref(fixture.targetID))

  const tabs = page.getByRole("tablist", { name: "Session view", exact: true })
  const terminal = page.locator("#terminal-panel")
  const views = page.getByRole("dialog", { name: "More options", exact: true })
  await tabs.getByRole("tab", { name: "More...", exact: true }).click()
  await views.getByRole("button", { name: "Terminal", exact: true }).click()
  await expect(views).toBeHidden()
  await expect(terminal.locator("textarea")).toBeEditable()
  await page.keyboard.press("ControlOrMeta+p")
  const dialog = page.getByRole("dialog")
  await dialog.getByRole("combobox").fill("README")
  await dialog.getByRole("option", { name: "/ README.md", exact: true }).click()
  await expect(dialog).toHaveCount(0)
  await expect(tabs.getByRole("tab", { selected: true })).toHaveText("More...")
  await expect(terminal).toBeVisible()

  await page.setViewportSize({ width: 1280, height: 900 })
  const panel = page.locator("#review-panel")
  await expect(panel.getByRole("tab", { name: "README.md", exact: true })).toHaveAttribute("aria-selected", "true")
  await expect(panel.getByText("contents:README.md", { exact: true })).toBeVisible()
})

test.describe("touch", () => {
  test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true })

  test.beforeEach(async ({ page }) => {
    await mockStressTimeline(page)
    await openStress(page)
    await page.goto("/")
    await expect(page.locator('[data-component="home-session-row"]')).toHaveCount(rows)
  })

  test("mobile project selection and drawer navigation preserve session identity", async ({ page }) => {
    const projects = page.getByRole("button", { name: "Projects", exact: true })
    await projects.click()
    const picker = page.getByRole("dialog", { name: "Projects", exact: true })
    await expect(picker.getByRole("button", { name: "All projects", exact: true })).toBeVisible()
    await picker.getByRole("button", { name: new RegExp(` ${fixture.project.name}$`) }).click()
    await expect(picker).toBeHidden()
    await expect(projects).toContainText(fixture.project.name)

    const trigger = page.locator('[data-slot="mobile-tabs-trigger"]')
    const drawer = page.locator('[data-slot="mobile-tabs-drawer"]')
    await trigger.click()
    await expect(trigger).toHaveAttribute("aria-expanded", "true")
    await expect(drawer.locator('[data-slot="tab-project"]')).toHaveCount(0)
    const settings = drawer.getByRole("button", { name: "Settings", exact: true })
    const help = drawer.getByRole("button", { name: "Help", exact: true })
    await expect(settings).toBeVisible()
    await expect(help).toBeVisible()
    expect((await settings.boundingBox())?.width).toBeGreaterThan((await help.boundingBox())?.width ?? 0)

    await drawer.locator('[data-slot="tab-link"]').filter({ hasText: fixture.expected.sourceTitle }).click()
    await expect(page).toHaveURL(new RegExp(`/session/${fixture.sourceID}$`))
    await expect(drawer).toBeHidden()
    await expect(trigger).toContainText(fixture.expected.sourceTitle)
    await expect(trigger).toBeFocused()
    await trigger.click()
    await drawer.getByRole("button", { name: "Home", exact: true }).click()
    await expect(page).toHaveURL("/")
    await expect(drawer).toBeHidden()
    await expect(page.locator('[data-component="home-session-row"]')).toHaveCount(rows)
  })

  test("mobile settings section menu stays above a full-width panel", async ({ page }) => {
    await page.locator('[data-slot="mobile-tabs-trigger"]').click()
    await page
      .locator('[data-slot="mobile-tabs-drawer"]')
      .getByRole("button", { name: "Settings", exact: true })
      .click()
    const settings = page.getByTestId("settings-screen")
    const menu = settings.getByRole("button", { name: "Preferences", exact: true })
    const panel = settings.getByRole("tabpanel")
    await expect(settings.getByRole("heading", { name: "General", exact: true })).toBeVisible()
    await expect(page).toHaveURL("/settings")
    await expect(menu).toBeVisible()
    await menu.click()
    await expect(page.getByRole("menuitemradio", { name: "Preferences", exact: true })).toBeChecked()
    await page.keyboard.press("Escape")
    await expect(page.getByRole("menuitemradio", { name: "Preferences", exact: true })).toBeHidden()
    await expect(settings).toBeVisible()
    await menu.click()
    await page.getByRole("menuitemradio", { name: "Models", exact: true }).click()
    await expect(settings.getByRole("heading", { name: "Models", exact: true })).toBeVisible()
    await expect(settings.getByRole("button", { name: "Models", exact: true })).toBeVisible()
    await expect(settings.getByRole("switch", { name: "Claude Opus 4.6", exact: true })).toBeAttached()
    await expect
      .poll(async () => {
        const navigation = await settings.getByRole("button", { name: "Models", exact: true }).boundingBox()
        const content = await panel.boundingBox()

        return !!navigation && !!content && navigation.y + navigation.height <= content.y
      })
      .toBe(true)
    await expect.poll(async () => (await panel.boundingBox())?.width ?? 0).toBeGreaterThan(350)
    await settings.getByRole("button", { name: "Back to app", exact: true }).click()
    await expect(page).toHaveURL("/")
    await expect(settings).toBeHidden()
    await expect(page.locator('[data-component="home-session-row"]')).toHaveCount(rows)
  })

  test.describe("tab drawer", () => {
    test.beforeEach(async ({ page }) => {
      await page.locator('[data-slot="mobile-tabs-trigger"]').click()
      await expect(page.locator('[data-slot="mobile-tabs-drawer"]')).toBeVisible()
      const drawer = page.locator('[data-slot="mobile-drawer-content"]')
      await expect
        .poll(() => drawer.evaluate((element) => new DOMMatrixReadOnly(getComputedStyle(element).transform).m42))
        .toBe(0)
      await expect(drawer).not.toHaveAttribute("data-transitioning")
    })

    test("reorders session tabs with touch", async ({ page }) => {
      const tabs = page.locator('[data-slot="vertical-tabs"] a')
      await expect(tabs).toContainText([fixture.expected.sourceTitle, fixture.expected.targetTitle])
      const target = tabs.filter({ hasText: fixture.expected.targetTitle })
      const source = tabs.filter({ hasText: fixture.expected.sourceTitle })
      const targetBox = await target.boundingBox()
      const handle = page
        .locator("[data-titlebar-tab-slot]")
        .filter({ hasText: fixture.expected.sourceTitle })
        .locator('[data-slot="tab-drag-handle"]')
      const handleBox = await handle.boundingBox()
      expect(targetBox).not.toBeNull()
      expect(handleBox).not.toBeNull()

      await touchGesture(page, {
        from: { x: handleBox!.x + handleBox!.width / 2, y: handleBox!.y + handleBox!.height / 2 },
        to: { x: targetBox!.x + targetBox!.width / 2, y: targetBox!.y + targetBox!.height / 2 },
      })

      await expect(tabs).toContainText([fixture.expected.targetTitle, fixture.expected.sourceTitle])
    })

    test("reorders session tabs from the drag handle with keyboard", async ({ page }) => {
      const tabs = page.locator('[data-slot="vertical-tabs"] a')
      const handle = page
        .locator("[data-titlebar-tab-slot]")
        .filter({ hasText: fixture.expected.sourceTitle })
        .locator('[data-slot="tab-drag-handle"]')

      await handle.focus()
      await expect(handle).toBeFocused()
      await page.keyboard.press("Space")
      const drag = page.locator("[data-dnd-dragging]")
      await expect(drag).toHaveCount(1)
      const startY = (await drag.boundingBox())!.y
      await page.keyboard.press("ArrowDown")
      await expect.poll(async () => (await drag.boundingBox())?.y ?? 0).toBeGreaterThan(startY)
      const nextY = (await drag.boundingBox())!.y
      await page.keyboard.press("ArrowDown")
      await expect.poll(async () => (await drag.boundingBox())?.y ?? 0).toBeGreaterThan(nextY)
      await page.keyboard.press("Space")

      await expect(tabs).toContainText([fixture.expected.targetTitle, fixture.expected.sourceTitle])
    })

    test("does not drag or open a menu from a touch hold on titles", async ({ page }) => {
      const tabs = page.locator('[data-slot="vertical-tabs"] a')
      const target = tabs.filter({ hasText: fixture.expected.targetTitle })
      const source = tabs.filter({ hasText: fixture.expected.sourceTitle })
      const targetBox = await target.boundingBox()
      const sourceBox = await source.boundingBox()
      expect(targetBox).not.toBeNull()
      expect(sourceBox).not.toBeNull()

      await touchGesture(
        page,
        {
          from: { x: sourceBox!.x + sourceBox!.width / 2, y: sourceBox!.y + sourceBox!.height / 2 },
          to: { x: targetBox!.x + targetBox!.width / 2, y: targetBox!.y + targetBox!.height / 2 },
        },
        { holdMs: 800 },
      )

      await expect(tabs).toContainText([fixture.expected.sourceTitle, fixture.expected.targetTitle])
      await expect(page.getByRole("menu")).toHaveCount(0)
    })

    test("opens the tab menu from its settings button and dismisses it outside", async ({ page }) => {
      const drawer = page.locator('[data-slot="mobile-tabs-drawer"]')
      const row = page.locator("[data-titlebar-tab-slot]").filter({ hasText: fixture.expected.sourceTitle })
      const settings = row.getByRole("button", { name: "Tab settings", exact: true })
      const handle = row.locator('[data-slot="tab-drag-handle"]')
      const close = row.getByRole("button", { name: "Close tab", exact: true })
      const homeBox = await drawer.getByRole("button", { name: "Home", exact: true }).boundingBox()
      const settingsBox = await settings.boundingBox()
      const handleBox = await handle.boundingBox()
      const closeBox = await close.boundingBox()
      expect(homeBox).not.toBeNull()
      expect(settingsBox).not.toBeNull()
      expect(handleBox).not.toBeNull()
      expect(closeBox).not.toBeNull()
      expect(settingsBox!.x).toBeLessThan(handleBox!.x)
      expect(handleBox!.x).toBeLessThan(closeBox!.x)

      await settings.click()
      const rename = page.getByRole("menuitem", { name: "Rename", exact: true })
      await expect(rename).toBeVisible()
      await page.touchscreen.tap(homeBox!.x + homeBox!.width / 2, homeBox!.y + homeBox!.height / 2)
      await expect(rename).toBeHidden()
      await expect(drawer).toBeVisible()
    })
  })
})

test.describe("touch tab gestures", () => {
  test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true })

  for (const tabGroups of [false, true]) {
    test(`swipes the session drawer without dragging tabs with tab groups ${tabGroups ? "enabled" : "disabled"}`, async ({
      page,
    }) => {
      await seedTabGestures(page, tabGroups)
      await page.getByRole("button", { name: "Tabs", exact: true }).click()
      const drawer = page.locator('[data-slot="mobile-tabs-drawer"]')
      const content = page.locator('[data-slot="mobile-drawer-content"]')
      await expect
        .poll(() => content.evaluate((element) => new DOMMatrixReadOnly(getComputedStyle(element).transform).m42))
        .toBe(0)
      await expect(content).not.toHaveAttribute("data-transitioning")

      const scroller = page.locator('[data-slot="vertical-tabs-scroll"]')
      await expect.poll(() => scroller.evaluate((element) => element.scrollHeight > element.clientHeight)).toBe(true)
      const links = drawer.locator('[data-slot="tab-link"]')
      const order = await links.evaluateAll((items) => items.map((item) => item.getAttribute("href")))
      const source = links.filter({ hasText: fixture.expected.sourceTitle })
      const box = await source.boundingBox()
      expect(box).not.toBeNull()
      const from = { x: box!.x + box!.width / 2, y: box!.y + box!.height / 2 }

      await touchSwipe(page, from, { x: from.x, y: from.y - 160 })

      await expect.poll(() => scroller.evaluate((element) => element.scrollTop)).toBeGreaterThan(0)
      await expect
        .poll(() => links.evaluateAll((items) => items.map((item) => item.getAttribute("href"))))
        .toEqual(order)
      await expect(page).toHaveURL("/")
    })
  }

  test("closes the tab settings menu when the session drawer scrolls", async ({ page }) => {
    await seedTabGestures(page, false)
    await page.getByRole("button", { name: "Tabs", exact: true }).click()
    const drawer = page.locator('[data-slot="mobile-tabs-drawer"]')
    const row = page.locator("[data-titlebar-tab-slot]").filter({ hasText: fixture.expected.sourceTitle })
    const settings = row.getByRole("button", { name: "Tab settings", exact: true })
    await settings.tap()
    const menu = page.getByRole("menu")
    await expect(menu.getByRole("menuitem", { name: "Rename", exact: true })).toBeVisible()
    await expect(settings).not.toHaveCSS("background-color", "rgba(0, 0, 0, 0)")

    const scroller = page.locator('[data-slot="vertical-tabs-scroll"]')
    await expect.poll(() => scroller.evaluate((element) => element.scrollHeight > element.clientHeight)).toBe(true)
    const point = await row.boundingBox()
    expect(point).not.toBeNull()
    await touchSwipe(
      page,
      { x: point!.x + 40, y: point!.y + point!.height / 2 },
      { x: point!.x + 40, y: point!.y - 160 },
    )

    await expect.poll(() => scroller.evaluate((element) => element.scrollTop)).toBeGreaterThan(0)
    await expect(menu).toBeHidden()
    await expect(drawer).toBeVisible()
    await expect(settings).not.toBeFocused()
    await expect(settings).not.toHaveAttribute("data-closing")
    await expect(settings).not.toHaveAttribute("data-expanded")
    await expect(settings).toHaveCSS("background-color", "rgba(0, 0, 0, 0)")
    await settings.focus()
    await expect(settings).toHaveCSS("background-color", "rgba(0, 0, 0, 0)")
    await settings.hover()
    await expect(settings).toHaveCSS("background-color", "rgba(0, 0, 0, 0)")
  })

  test("keeps the horizontal session strip scrollable without dragging tabs", async ({ page }) => {
    await seedTabGestures(page, false)
    await expect(page.getByRole("button", { name: "Tabs", exact: true })).toBeVisible()
    await page.setViewportSize({ width: 820, height: 720 })
    const scroller = page.locator('[data-slot="titlebar-tabs-scroll"]')
    await expect.poll(() => scroller.evaluate((element) => element.scrollWidth > element.clientWidth)).toBe(true)
    const links = scroller.locator("[data-titlebar-tab-link]")
    const order = await links.evaluateAll((items) => items.map((item) => item.getAttribute("href")))
    const target = links.filter({ hasText: fixture.expected.targetTitle })
    const box = await target.boundingBox()
    expect(box).not.toBeNull()
    const from = { x: box!.x + box!.width / 2, y: box!.y + box!.height / 2 }

    await page.clock.install({ time: new Date("2026-12-01T00:00:00Z") })
    const pointer = {
      pointerType: "touch",
      pointerId: 1,
      isPrimary: true,
      button: 0,
      buttons: 1,
      clientX: from.x,
      clientY: from.y,
    }
    await target.dispatchEvent("pointerdown", pointer)
    await page.clock.fastForward(300)
    await target.dispatchEvent("pointermove", { ...pointer, clientX: from.x - 140 })
    await target.dispatchEvent("pointerup", { ...pointer, buttons: 0 })
    await page.clock.resume()

    await expect(page).toHaveURL("/")
    await expect.poll(() => links.evaluateAll((items) => items.map((item) => item.getAttribute("href")))).toEqual(order)
    await page.mouse.move(from.x, from.y)
    await page.mouse.wheel(160, 0)
    await expect.poll(() => scroller.evaluate((element) => element.scrollLeft)).toBeGreaterThan(0)
  })
})

async function seedTabGestures(page: Page, tabGroups: boolean) {
  await mockWorkspace(page, {
    name: fixture.project.name,
    directory: fixture.directory,
    project: { id: fixture.project.id },
    sessions: fixture.sessions.map((item) => ({ id: item.id, title: item.title })),
    seed: {
      tabs: [
        fixture.sourceID,
        fixture.targetID,
        ...Array.from({ length: 24 }, (_, index) => ({
          draft: `swipe-draft-${index}`,
          directory: fixture.directory,
        })),
      ],
      settings: { general: { tabGroups } },
    },
  })
  await page.goto("/")
}

async function pausePageClock(page: Page) {
  await page.clock.install({ time: new Date("2026-12-01T00:00:00Z") })
  await page.clock.pauseAt(new Date("2026-12-01T00:00:01Z"))
}

async function touchSwipe(page: Page, from: { x: number; y: number }, to: { x: number; y: number }) {
  await touchGesture(page, { from, to }, { cancel: true })
}

async function touchGesture(
  page: Page,
  input: { from: { x: number; y: number }; to: { x: number; y: number } },
  options: { holdMs?: number; cancel?: boolean } = {},
) {
  // Freeze activation timers so the emulated gesture has deterministic timing.
  await pausePageClock(page)
  const client = await page.context().newCDPSession(page)
  await client.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ ...input.from, id: 1 }] })
  if (options.holdMs) await page.clock.fastForward(options.holdMs)
  await page.clock.resume()
  for (const step of [1, 2, 3, 4, 5, 6]) {
    await client.send("Input.dispatchTouchEvent", {
      type: "touchMove",
      touchPoints: [
        {
          x: input.from.x + ((input.to.x - input.from.x) * step) / 6,
          y: input.from.y + ((input.to.y - input.from.y) * step) / 6,
          id: 1,
        },
      ],
    })
  }
  await client.send("Input.dispatchTouchEvent", { type: options.cancel ? "touchCancel" : "touchEnd", touchPoints: [] })
  await client.detach()
}

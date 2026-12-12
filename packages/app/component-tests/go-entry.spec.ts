import { expect, test } from "../../lab/playwright/test"

const card = '[data-component="go-first-run"]'

const tip = '[data-component="new-session-tip"]'

const goDialog = '[data-component="go-onboarding"]'

test("the first-run choice offers Go, free models and your own provider", async ({ mount }) => {
  const component = await mount("app-new-session-draft--first-run-choice")
  const choice = component.locator(card)

  await expect(choice).toContainText("Choose how OpenCode runs models")
  await expect(component.getByRole("group", { name: "Choose how OpenCode runs models" })).toBeVisible()
  await expect(choice.locator('[data-door="go"]')).toContainText(
    "Reliable access to the best open-weight models · $10/mo",
  )
  await expect(choice.locator('[data-door="go"]')).toContainText("Sign in & get Go")
  await expect(choice.locator('[data-door="free"]')).toContainText("Current")
  await expect(choice.locator('[data-door="free"]')).toContainText("Keep using free")
  await expect(choice.locator('[data-door="byok"]')).toContainText("Connect")
  await expect(component.locator(tip)).toHaveCount(0)
  await expect(component.getByRole("textbox", { name: "Prompt", exact: true })).toBeEditable()
})

test("the first-run choice is hidden once a provider is connected", async ({ mount }) => {
  const component = await mount("app-new-session-draft--first-run-choice", { args: { firstRun: false } })

  await expect(component.getByRole("textbox", { name: "Prompt", exact: true })).toBeVisible()
  await expect(component.locator(card)).toHaveCount(0)
})

test("with the control arm, a first run keeps the provider tip and shows no choice", async ({ mount }) => {
  const component = await mount("app-new-session-draft--first-run-choice", { args: { arm: "off" } })

  await expect(component.locator(tip)).toBeVisible()
  await expect(component.locator(card)).toHaveCount(0)
})

test("with the remote kill switch on, a treatment first run keeps the provider tip and shows no choice", async ({
  mount,
}) => {
  const component = await mount("app-new-session-draft--first-run-choice", { args: { killed: true } })

  await expect(component.locator(tip)).toBeVisible()
  await expect(component.locator(card)).toHaveCount(0)
})

test("with flags unresolved, a treatment first run keeps the provider tip and shows no choice", async ({ mount }) => {
  const component = await mount("app-new-session-draft--first-run-choice", { args: { flagsPending: true } })

  await expect(component.locator(tip)).toBeVisible()
  await expect(component.locator(card)).toHaveCount(0)
})

test("on web, a first run keeps the provider tip and is never bucketed", async ({ mount, page }) => {
  const component = await mount("app-new-session-draft--first-run-choice", { args: { desktop: false } })

  await expect(component.locator(tip)).toBeVisible()
  await expect(component.locator(card)).toHaveCount(0)
  expect(await page.evaluate(() => localStorage.getItem("opencode.global.dat:install.id"))).toBeNull()
})

test("Sign in & get Go opens the Go dialog", async ({ mount, page }) => {
  const component = await mount("app-new-session-draft--first-run-choice")

  await component.locator(`${card} [data-door="go"]`).click()
  await expect(page.locator(goDialog)).toHaveAttribute("data-state", "intro")
})

test("Connect opens the provider picker", async ({ mount, page }) => {
  const component = await mount("app-new-session-draft--first-run-choice")

  await component.locator(`${card} [data-door="byok"]`).click()
  await expect(page.getByRole("dialog", { name: "Integrations" })).toBeVisible()
  await expect(page.locator(goDialog)).toHaveCount(0)
})

for (const [name, action] of [
  ["Keep using free", '[data-door="free"]'],
  ["Dismiss", '[data-action="dismiss"]'],
]) {
  test(`${name} dismisses the first-run choice for good`, async ({ mount }) => {
    const component = await mount("app-new-session-draft--first-run-choice")

    await component.locator(`${card} ${action}`).click()
    await expect(component.locator(card)).toHaveCount(0)
    await expect(component.getByRole("textbox", { name: "Prompt", exact: true })).toBeFocused()

    const again = await mount("app-new-session-draft--first-run-choice")
    await expect(again.getByRole("textbox", { name: "Prompt", exact: true })).toBeVisible()
    await expect(again.locator(tip)).toBeVisible()
    await expect(again.locator(card)).toHaveCount(0)
  })
}

test("the provider picker lists Go first under Popular and opens the Go dialog", async ({ mount, page }) => {
  await mount("app-dialog-connect-provider--picker-go-listed")
  const go = page.locator('[data-provider-id="opencode-go"]')

  await expect(page.locator("section", { hasText: "Popular" }).locator("[data-provider-id]").first()).toHaveAttribute(
    "data-provider-id",
    "opencode-go",
  )
  await expect(go).toContainText("Low cost subscription for everyone · $10/mo")

  await go.click()
  await expect(page.locator(goDialog)).toHaveAttribute("data-state", "intro")
})

test("with the control arm, the provider picker hides Go until it's connected", async ({ mount, page }) => {
  await mount("app-dialog-connect-provider--picker-go-listed", { args: { arm: "off" } })

  await expect(page.locator('[data-provider-id="opencode"]')).toBeVisible()
  await expect(page.locator('[data-provider-id="opencode-go"]')).toHaveCount(0)
})

test("with the remote kill switch on, the provider picker hides Go until it's connected", async ({ mount, page }) => {
  await mount("app-dialog-connect-provider--picker-go-listed", { args: { killed: true } })

  await expect(page.locator('[data-provider-id="opencode"]')).toBeVisible()
  await expect(page.locator('[data-provider-id="opencode-go"]')).toHaveCount(0)
})

test("with flags unresolved, the provider picker hides Go until it's connected", async ({ mount, page }) => {
  await mount("app-dialog-connect-provider--picker-go-listed", { args: { flagsPending: true } })

  await expect(page.locator('[data-provider-id="opencode"]')).toBeVisible()
  await expect(page.locator('[data-provider-id="opencode-go"]')).toHaveCount(0)
})

test("on web, the provider picker hides Go until it's connected", async ({ mount, page }) => {
  await mount("app-dialog-connect-provider--picker-go-listed", { args: { desktop: false } })

  await expect(page.locator('[data-provider-id="opencode"]')).toBeVisible()
  await expect(page.locator('[data-provider-id="opencode-go"]')).toHaveCount(0)
})

const popular = ".settings-section:has(.settings-providers-view-all) .settings-provider-row"

test("Settings lists Go first under Popular and opens the Go dialog", async ({ mount, page }) => {
  const component = await mount("app-dialog-settings--providers-go-listed")
  const first = component.locator(popular).first()

  await expect(first).toContainText("OpenCode Go")
  await expect(first).toContainText("Low cost subscription for everyone · $10/mo")

  await first.getByRole("button", { name: "Connect" }).click()
  await expect(page.locator(goDialog)).toHaveAttribute("data-state", "intro")
})

test("with the control arm, Settings hides Go until it's connected", async ({ mount }) => {
  const component = await mount("app-dialog-settings--providers-go-listed", { args: { arm: "off" } })

  await expect(component.locator(popular).first()).toContainText("OpenCode Console")
  await expect(component.locator(popular, { hasText: "OpenCode Go" })).toHaveCount(0)
})

test("with the remote kill switch on, Settings hides Go until it's connected", async ({ mount }) => {
  const component = await mount("app-dialog-settings--providers-go-listed", { args: { killed: true } })

  await expect(component.locator(popular).first()).toContainText("OpenCode Console")
  await expect(component.locator(popular, { hasText: "OpenCode Go" })).toHaveCount(0)
})

test("with flags unresolved, Settings hides Go until it's connected", async ({ mount }) => {
  const component = await mount("app-dialog-settings--providers-go-listed", { args: { flagsPending: true } })

  await expect(component.locator(popular).first()).toContainText("OpenCode Console")
  await expect(component.locator(popular, { hasText: "OpenCode Go" })).toHaveCount(0)
})

test("on web, Settings hides Go until it's connected", async ({ mount }) => {
  const component = await mount("app-dialog-settings--providers-go-listed", { args: { desktop: false } })

  await expect(component.locator(popular).first()).toContainText("OpenCode Console")
  await expect(component.locator(popular, { hasText: "OpenCode Go" })).toHaveCount(0)
})

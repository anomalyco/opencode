import type { Page } from "@playwright/test"
import { expect, test } from "../../lab/playwright/test"

const cases = [
  {
    id: "intro",
    state: "intro",
    text: [
      "OpenCode Go",
      "Reliable access to the best open-weight models for $10/month.",
      "Go models show up in the model picker as soon as you've paid",
      "Checkout opens in your browser",
    ],
    buttons: { close: "Not now", start: "Sign in & subscribe" },
  },
  {
    id: "intro-signed-in",
    state: "intro",
    text: ["Signed in to Personal"],
    buttons: { close: "Not now", start: "Continue to checkout" },
  },
  {
    id: "signing-in",
    state: "signing-in",
    text: ["Sign in to OpenCode", "Finish signing in in your browser. This window updates on its own."],
    buttons: { cancel: "Cancel" },
  },
  {
    id: "checkout",
    state: "checkout",
    text: [
      "Finish checkout in your browser",
      "Subscribing Personal to OpenCode Go. This window updates on its own once you've paid.",
    ],
    buttons: { cancel: "Cancel", reopen: "Reopen checkout" },
  },
  {
    id: "checkout-slow",
    state: "slow",
    text: [
      "Still waiting for Go to start on Personal. If you've paid, it can take a minute.",
      "Not an owner or admin? Ask one, or switch workspace.",
    ],
    buttons: { cancel: "Cancel", reopen: "Reopen checkout" },
  },
  {
    id: "checkout-stalled",
    state: "stalled",
    text: ["Still waiting for Go to start on Personal."],
    buttons: { cancel: "Cancel", checkAgain: "Check again" },
  },
  {
    id: "not-admin",
    state: "not-admin",
    text: ["Acme doesn't have Go yet", "Only an owner or admin of Acme can subscribe it."],
    buttons: { close: "Keep using free models", switchWorkspace: "Switch workspace" },
  },
  {
    id: "failed",
    state: "failed",
    text: ["We couldn't confirm Go", "If checkout finished, Go shows up on Personal within a few minutes."],
    buttons: { close: "Close", retry: "Try again" },
  },
  {
    id: "active",
    state: "active",
    text: [
      "You're on Go",
      "OpenCode Go is active on Personal.",
      "Kimi K3",
      "Selected for new sessions. Change it any time in the model picker.",
      "Usage lives in /usage, Settings › Providers and the model picker.",
    ],
    buttons: { viewUsage: "View usage", close: "Start building" },
  },
  {
    id: "active-choose-model",
    state: "active",
    text: ["You're on Go", "Pick a Go model in the model picker to start using Go."],
    buttons: { viewUsage: "View usage", chooseModel: "Choose a Go model" },
  },
] as const

for (const item of cases) {
  test(`Go onboarding ${item.id} shows its copy and actions`, async ({ mount, page }) => {
    await mount(`app-go-onboarding--${item.id}`)
    const dialog = page.locator('[data-component="go-onboarding"]')

    await expect(dialog).toHaveAttribute("data-state", item.state)

    for (const text of item.text) await expect(dialog).toContainText(text)

    // Failed can show mid-checkout after usage errors, when the user may already have paid.
    if (item.id === "failed") await expect(dialog).not.toContainText("Nothing was charged")

    const actions = dialog.locator("[data-action]")
    await expect(actions).toHaveCount(Object.keys(item.buttons).length)

    for (const [action, label] of Object.entries(item.buttons))
      await expect(dialog.locator(`[data-action="${action}"]`)).toHaveText(label)
  })
}

for (const item of [
  { id: "intro", hint: "Le paiement s’ouvre dans votre navigateur" },
  { id: "intro-signed-in", hint: "Connecté à Personal" },
]) {
  test(`Go onboarding ${item.id} shows its whole footer hint in French`, async ({ mount, page }) => {
    await mount(`app-go-onboarding--${item.id}`, { globals: { locale: "fr" } })
    await page.evaluate(() => document.fonts.ready.then(() => undefined))
    const dialog = page.locator('[data-component="go-onboarding"]')
    const hint = dialog.locator('[data-slot="go-onboarding-hint"]')

    await expect(hint).toHaveText(item.hint)
    await expect(hint).toBeInViewport({ ratio: 1 })
    const size = await hint.evaluate((node) => ({ scroll: node.scrollWidth, client: node.clientWidth }))
    expect(size.scroll).toBeLessThanOrEqual(size.client)
  })
}

test("Go onboarding active shows each Go window's usage", async ({ mount, page }) => {
  await mount("app-go-onboarding--active")
  const meters = page.locator('[data-slot="go-onboarding-meter"]')

  await expect(meters).toHaveCount(3)
  await expect(meters.nth(0)).toContainText("5-hour")
  await expect(meters.nth(0)).toContainText("0% used · Resets in")
  await expect(meters.nth(2)).toContainText("Monthly")
})

test("with go_onboarding off, Subscribe to Go keeps opening the website and the OpenCode sign-in", async ({
  mount,
  page,
}) => {
  await mount("session-free-limit--limit-reached")
  await page.locator('[data-action="session-free-limit-subscribe"]').click()

  await expect(page.locator('[data-component="provider-connect-content"]')).toBeVisible()
  await expect(page.locator('[data-component="go-onboarding"]')).toHaveCount(0)
})

test("with the treatment arm, Subscribe to Go opens the Go dialog", async ({ mount, page }) => {
  await mount("session-free-limit--limit-reached", {
    args: { goOnboarding: true, arm: "on", desktop: true },
  })
  await page.locator('[data-action="session-free-limit-subscribe"]').click()

  await expect(page.locator('[data-component="go-onboarding"]')).toHaveAttribute("data-state", "intro")
  await expect(page.locator('[data-component="provider-connect-content"]')).toHaveCount(0)
})

test("with the control arm, Subscribe to Go keeps opening the website and the OpenCode sign-in", async ({
  mount,
  page,
}) => {
  await mount("session-free-limit--limit-reached", {
    args: { goOnboarding: true, arm: "off", desktop: true },
  })
  await page.locator('[data-action="session-free-limit-subscribe"]').click()

  await expect(page.locator('[data-component="provider-connect-content"]')).toBeVisible()
  await expect(page.locator('[data-component="go-onboarding"]')).toHaveCount(0)
})

test("with the remote kill switch on, a treatment Subscribe to Go opens the website and the OpenCode sign-in", async ({
  mount,
  page,
}) => {
  await mount("session-free-limit--limit-reached", {
    args: { goOnboarding: true, killed: true, arm: "on", desktop: true },
  })
  await page.locator('[data-action="session-free-limit-subscribe"]').click()

  await expect(page.locator('[data-component="provider-connect-content"]')).toBeVisible()
  await expect(page.locator('[data-component="go-onboarding"]')).toHaveCount(0)
})

test("on web, Subscribe to Go keeps opening the website and never buckets", async ({ mount, page }) => {
  await mount("session-free-limit--limit-reached", {
    args: { goOnboarding: true, desktop: false },
  })
  await page.locator('[data-action="session-free-limit-subscribe"]').click()

  await expect(page.locator('[data-component="provider-connect-content"]')).toBeVisible()
  await expect(page.locator('[data-component="go-onboarding"]')).toHaveCount(0)
  expect(await page.evaluate(() => localStorage.getItem("opencode.global.dat:install.id"))).toBeNull()
})

test("the driven dialog starts sign-in, cancels back to the intro, and closes on Not now", async ({ mount, page }) => {
  await mount("app-go-onboarding--driven")
  const dialog = page.locator('[data-component="go-onboarding"]')

  await expect(dialog).toHaveAttribute("data-state", "intro")
  await expect(dialog.locator('[data-action="start"]')).toHaveText("Sign in & subscribe")

  await dialog.locator('[data-action="start"]').click()
  await expect(dialog).toHaveAttribute("data-state", "signing-in")

  await dialog.locator('[data-action="cancel"]').click()
  await expect(dialog).toHaveAttribute("data-state", "intro")

  await dialog.locator('[data-action="close"]').click()
  await expect(dialog).toHaveCount(0)
})

test("the driven sign-in offers the link when the browser doesn't open", async ({ mount, page }) => {
  await mount("app-go-onboarding--driven-browser-failed")
  const dialog = page.locator('[data-component="go-onboarding"]')

  await dialog.locator('[data-action="start"]').click()
  await expect(dialog).toHaveAttribute("data-state", "signing-in")
  await expect(dialog).toContainText("We couldn't open your browser.")
  await expect(dialog.locator('[data-action="copySignIn"]')).toHaveText("Copy sign-in link")
  await expect(dialog.locator('[data-action="openSignIn"]')).toHaveText("Open browser again")
})

const pay = (page: Page) =>
  page.evaluate(() => {
    document.querySelector<HTMLElement>('[data-testid="go-lab-pay"]')?.click()
    window.dispatchEvent(new Event("focus"))
  })

test("the driven checkout opens the workspace's Go page with the return window and arm", async ({ mount, page }) => {
  await mount("app-go-onboarding--driven-signed-in")
  const dialog = page.locator('[data-component="go-onboarding"]')

  await dialog.locator('[data-action="start"]').click()
  await expect(dialog).toHaveAttribute("data-state", "checkout")
  await expect(page.getByTestId("go-lab-opened")).toHaveText(
    "https://opencode.ai/console/wrk_personal/go?from=desktop&window=lab-window&arm=on",
  )
})

test("the driven checkout activates Go and selects a Go model over the free one", async ({ mount, page }) => {
  await mount("app-go-onboarding--driven-signed-in")
  const dialog = page.locator('[data-component="go-onboarding"]')
  const model = page.getByTestId("go-lab-model")

  await expect(model).toHaveText("Big Pickle")
  await expect(dialog.locator('[data-action="start"]')).toHaveText("Continue to checkout")

  await dialog.locator('[data-action="start"]').click()
  await expect(dialog).toHaveAttribute("data-state", "checkout")

  await pay(page)
  await expect(dialog).toHaveAttribute("data-state", "active")
  await expect(dialog).toContainText("DeepSeek V4 Pro")
  await expect(model).toHaveText("DeepSeek V4 Pro")
})

test("a checkout closed with Cancel still activates Go on the next app focus", async ({ mount, page }) => {
  await mount("app-go-onboarding--driven-signed-in")
  const dialog = page.locator('[data-component="go-onboarding"]')

  await dialog.locator('[data-action="start"]').click()
  await expect(dialog).toHaveAttribute("data-state", "checkout")
  await dialog.locator('[data-action="cancel"]').click()
  await expect(dialog).toHaveCount(0)

  await pay(page)
  await expect(page.getByTestId("go-lab-model")).toHaveText("DeepSeek V4 Pro")
})

test("reopening the dialog drops the recheck a cancelled checkout left", async ({ mount, page }) => {
  await mount("app-go-onboarding--driven-signed-in")
  const dialog = page.locator('[data-component="go-onboarding"]')

  await dialog.locator('[data-action="start"]').click()
  await expect(dialog).toHaveAttribute("data-state", "checkout")
  await dialog.locator('[data-action="cancel"]').click()
  await expect(dialog).toHaveCount(0)

  await page.getByRole("button", { name: "Open" }).click()
  await dialog.locator('[data-action="close"]').click()
  await expect(dialog).toHaveCount(0)

  await pay(page)
  // The usage read a live recheck would start has had time to land and select a model.
  await page.waitForTimeout(500)
  await expect(page.getByTestId("go-lab-model")).toHaveText("Big Pickle")
})

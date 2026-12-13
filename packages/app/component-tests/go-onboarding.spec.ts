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

    const actions = dialog.locator("[data-action]")
    await expect(actions).toHaveCount(Object.keys(item.buttons).length)

    for (const [action, label] of Object.entries(item.buttons))
      await expect(dialog.locator(`[data-action="${action}"]`)).toHaveText(label)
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

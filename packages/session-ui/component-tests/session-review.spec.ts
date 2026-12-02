import { expect, test } from "../../lab/playwright/test"

// The browser runs in en-US, so a count formatted for the system reads "1,234".
test("formats large diff line counts for the app language", async ({ mount }) => {
  const root = await mount("components-session-review--large-diff", { globals: { locale: "de" } })
  await expect(root.locator('[data-slot="session-review-large-diff-meta"]')).toHaveText(
    "Limit: 500 geänderte Zeilen. Aktuell: 1.234 geänderte Zeilen.",
  )
})

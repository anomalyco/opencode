import { expect, test } from "../../lab/playwright/test"

test("Google AI Ultra shows pooled allowance, stacked breakdown, thresholds and unavailable state", async ({
  mount,
  page,
}) => {
  await mount("app-dialog-usage--google-plan")
  const dialog = page.getByRole("dialog")

  await expect(dialog).toContainText("Google AI Ultra")
  await expect(dialog).toContainText("80% used")
  await expect(dialog).toContainText("20% remaining")
  await expect(dialog).toContainText("Share of monthly allowance used so far")
  await expect(dialog).toContainText("Gemini 4 Hydrogen")
  await expect(dialog).toContainText("50%")
  await expect(dialog.locator('[data-slot="usage-track-fill"]')).toHaveAttribute("data-tone", "warning")
  await expect(dialog.locator('[data-slot="usage-stacked-segment"]')).toHaveCount(3)
  await expect(dialog).not.toContainText("OpenCode Console")

  await mount("app-dialog-usage--google-plan-critical")
  await expect(page.getByRole("dialog").locator('[data-slot="usage-track-fill"]')).toHaveAttribute("data-tone", "danger")
  await expect(page.getByRole("dialog")).toContainText("96.4% used")
  await expect(page.getByRole("dialog")).toContainText("3.6% remaining")

  await mount("app-dialog-usage--google-plan-zero")
  await expect(page.getByRole("dialog")).toContainText("0% used")
  await expect(page.getByRole("dialog").locator('[data-slot="usage-model-breakdown"]')).toHaveCount(0)

  await mount("app-dialog-usage--google-plan-unavailable")
  await expect(page.getByRole("dialog")).toContainText("Usage temporarily unavailable")
  await expect(page.getByRole("dialog")).not.toContainText("0% used")
  await expect(page.getByRole("dialog")).not.toContainText("100% used")
})
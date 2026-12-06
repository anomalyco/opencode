import { expect, test } from "../../lab/playwright/test"

for (const next of [false, true]) {
  test.describe(next ? "New timeline" : "Original timeline", () => {
    test("discloses full synthetic messages using independent, keyboard-accessible expanders", async ({
      mount,
      page,
    }) => {
      const root = await mount("synthetic-message-notices--messages", { args: { next } })

      const updates = root.getByRole("button", { name: "Updates", exact: true })

      await updates.click()

      const review = root.getByRole("button", { name: "Message from Review", exact: true })
      const legacy = root.getByRole("button", { name: "Plugin update", exact: true })
      await expect(review).toHaveAttribute("aria-expanded", "false")
      await expect(legacy).toHaveAttribute("aria-expanded", "false")
      const body = root.getByText("[agent-message from ses_review]", { exact: false })
      await expect(body).toBeHidden()

      await review.focus()
      await page.keyboard.press("Enter")
      await expect(review).toHaveAttribute("aria-expanded", "true")
      await expect(body).toBeVisible()

      const text =
        "[agent-message from ses_review]\nReview findings:\n\n  Keep the indentation.\n\tKeep the tab.\n<script>not executable</script>\nمرحبا — src/session.ts\n"

      expect(await body.textContent()).toBe(text)
      await expect(body).toHaveCSS("white-space", "pre-wrap")
      await expect(body).toHaveCSS("user-select", "text")
      await body.selectText()
      // Native selection omits the final, unrendered newline; textContent above must retain it.
      expect(await page.evaluate(() => window.getSelection()?.toString())).toBe(text.trimEnd())
      await expect(body.locator("script")).toHaveCount(0)
      await expect(legacy).toHaveAttribute("aria-expanded", "false")

      await legacy.click()
      await expect(root.getByText("A legacy producer has no sender metadata.", { exact: false })).toBeVisible()
      await updates.click()
      await expect(review).toHaveCount(0)
      await expect(body).toHaveCount(0)
      await updates.click()
      await expect(review).toHaveAttribute("aria-expanded", "true")
      await expect(legacy).toHaveAttribute("aria-expanded", "true")
      await review.focus()
      await page.keyboard.press("Space")
      await expect(review).toHaveAttribute("aria-expanded", "false")
      await expect(body).toBeHidden()
      await expect(legacy).toHaveAttribute("aria-expanded", "true")
    })

    test("keeps simple synthetic updates and special notices out of message disclosures", async ({ mount }) => {
      const root = await mount("synthetic-message-notices--messages", { args: { next } })
      await root.getByRole("button", { name: "Updates", exact: true }).click()
      const notices = root.locator('[data-slot="session-timeline-notice"]')

      for (const label of [
        "An update already shown in full",
        "An update without a body",
        "Continuing after restart",
        "Script finished",
        ...(next ? [] : ["review finished", "Shell finished", "Goal: Finish the review"]),
      ]) {
        const notice = notices.filter({ hasText: label })
        await expect(notice).toBeVisible()
        await expect(notice.locator('[data-slot="collapsible-trigger"]')).toHaveCount(0)
      }

      if (next) {
        await expect(root.getByText("Finish the review", { exact: true })).toBeVisible()
        const agent = root.locator('[data-slot="timeline-event-item"][data-kind="subagent"]')
        await expect(agent).toContainText("Completed")
        await expect(agent).toContainText("Search code")
        const shell = root.getByRole("button", { name: "Finished 1 shell", exact: true })
        await expect(shell).toHaveAttribute("aria-expanded", "false")
        await shell.click()
        await expect(root.locator('[data-slot="timeline-event-item"][data-kind="shell"]')).toContainText(
          "Build finished",
        )
      }

      await expect(root.getByText("Internal subagent result")).toHaveCount(0)
      await expect(root.getByText("Internal restart instructions")).toHaveCount(0)
      await expect(root.getByText("Internal shell result")).toHaveCount(0)
      await expect(root.getByText("Internal script result")).toHaveCount(0)
      await expect(root.getByText("Internal goal kickoff instructions")).toHaveCount(0)
      await expect(root.getByText("An update without a description")).toHaveCount(0)
    })
  })
}

// Moved from packages/app/e2e/regression/session-timeline-notices.spec.ts
test("renders the moved location notice as a timeline divider", async ({ mount, page }) => {
  const directory = `/Users/usrnk1/Developer/opencode/${"nested-directory/".repeat(24)}session`
  await page.setViewportSize({ width: 480, height: 720 })
  const timeline = await mount("current-session-timeline-rows--conversation", { args: { scenario: "location" } })
  const notice = timeline.locator('[data-slot="session-timeline-notice"][data-type="location-switched"]')
  const label = notice.locator('[data-slot="session-timeline-notice-label"]')
  const value = notice.locator('[data-slot="session-timeline-notice-value"]')
  const tooltipTrigger = notice.locator('[data-component="tooltip-v2-trigger"]')

  await expect(label).toHaveText("Moved to")
  await expect(value).toHaveText(directory)
  await expect(notice).not.toContainText("·")
  await expect(notice.locator("svg")).toHaveCount(0)
  await expect(notice).toHaveCSS("padding-top", "8px")
  await expect(notice).toHaveCSS("padding-bottom", "8px")
  await expect(label).toHaveCSS("font-size", "13px")
  await expect(label).toHaveCSS("font-weight", "440")
  await expect(label).toHaveCSS("line-height", "16px")
  await expect(value).toHaveCSS("font-size", "13px")
  await expect(value).toHaveCSS("font-weight", "440")
  await expect(value).toHaveCSS("line-height", "16px")
  await expect(value).toHaveCSS("text-overflow", "ellipsis")
  await expect(value).toHaveCSS("white-space", "nowrap")
  await expect(value).toHaveAttribute("dir", "ltr")
  await expect.poll(() => value.evaluate((element) => element.scrollWidth > element.clientWidth)).toBe(true)

  const tooltip = page.getByText("Session working directory changed", { exact: true })
  await label.hover()
  await expect(tooltip).toBeVisible()
  await page.mouse.move(0, 0)
  await expect(tooltip).toBeHidden()
  await tooltipTrigger.focus()
  await expect(tooltipTrigger).toBeFocused()
  await expect(tooltip).toBeVisible()
})

import { expect, test } from "../../lab/playwright/test"

test("a sign-in notice keeps the text after each link and every link", async ({ mount, page }) => {
  await mount("app-dialog-connect-provider--sign-in-notice-links")
  const notice = page.getByRole("dialog").locator("p").filter({ hasText: "Acme logs requests for review." })

  await expect(notice).toHaveText(
    "Acme logs requests for review. Learn more Plan limits also apply. Learn more Ask your admin to raise them.",
  )
  await expect(notice.getByRole("link", { name: "Learn more" })).toHaveCount(2)
  await expect(notice.getByRole("link", { name: "Learn more" }).nth(1)).toHaveAttribute(
    "href",
    "https://acme.example/limits",
  )
})

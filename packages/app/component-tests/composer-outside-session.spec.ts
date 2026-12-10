import { expect, test } from "../../lab/playwright/test"

// Composer pages mount without a session route or a connected server, so the Lab must provide what the composer reads
// from them. #68325 made every one of these pages throw on mount ("Tabs context must be used within a context provider",
// then "location.flag is not a function") until #69479 mocked the session layout and location flags.
for (const id of [
  "opencode-composer-flow--empty-draft",
  "app-new-session-draft--main-checkout",
  "session-activity-chips--subagents-and-shells",
  "session-composer-docks--empty",
]) {
  test(`mounts the composer outside a session on ${id}`, async ({ mount, page }) => {
    const errors: string[] = []
    page.on("pageerror", (error) => errors.push(error.message))

    const component = await mount(id)

    await expect(component.getByRole("textbox", { name: "Prompt", exact: true })).toBeVisible()
    expect(errors).toEqual([])
  })
}
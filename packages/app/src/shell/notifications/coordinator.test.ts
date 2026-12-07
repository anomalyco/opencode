import { afterEach, expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createNotificationCoordinator } from "./coordinator"

const disposers: VoidFunction[] = []

afterEach(() => {
  disposers.splice(0).forEach((dispose) => dispose())
  Object.defineProperty(document, "hidden", { configurable: true, value: false })
})

// Publication takes two animation frames, so waiting two of our own, queued after it, lets it finish.
const frames = () =>
  new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(undefined))))

const coordinatorRoot = () => {
  let coordinator!: ReturnType<typeof createNotificationCoordinator>
  disposers.push(
    createRoot((dispose) => {
      coordinator = createNotificationCoordinator()

      return dispose
    }),
  )

  return coordinator
}

test("publishes an announcement after its render frames", async () => {
  const coordinator = coordinatorRoot()

  expect(coordinator.announce({ id: "phase:1", text: "Responding", priority: "activity" })).toBeTrue()
  expect(coordinator.announcement()).toBe("")

  await frames()

  expect(coordinator.announcement()).toBe("Responding")
})

test("cancels a request before its scheduled live-region publication", async () => {
  const coordinator = coordinatorRoot()

  expect(coordinator.announce({ id: "permission:request-1", text: "Approval required", priority: "action" })).toBeTrue()

  coordinator.cancelAnnouncement("permission:request-1")
  await frames()

  expect(coordinator.announcement()).toBe("")
})

test("leaves the live region empty after a group outcome is discarded before publication", async () => {
  const coordinator = coordinatorRoot()

  const outcome = {
    id: "outcome:1",
    text: "Response complete",
    priority: "outcome" as const,
    group: "session",
  }

  expect(coordinator.announce(outcome)).toBeTrue()
  coordinator.discardGroupAnnouncements("session", "outcome")

  await frames()

  expect(coordinator.announcement()).toBe("")
})

test("drops an unpublished announcement when the window is hidden and does not replay it on return", async () => {
  const coordinator = coordinatorRoot()
  // happy-dom has no window manager, so a hidden document is the one browser boundary this test sets by hand.
  const hide = (hidden: boolean) => Object.defineProperty(document, "hidden", { configurable: true, value: hidden })

  expect(
    coordinator.announce({ id: "outcome:1", text: "Response complete", priority: "outcome", group: "session" }),
  ).toBeTrue()

  hide(true)
  document.dispatchEvent(new window.Event("visibilitychange"))
  expect(
    coordinator.announce({ id: "phase:1", text: "Responding", priority: "activity", group: "session" }),
  ).toBeFalse()

  hide(false)
  document.dispatchEvent(new window.Event("visibilitychange"))
  await frames()

  expect(coordinator.announcement()).toBe("")
})

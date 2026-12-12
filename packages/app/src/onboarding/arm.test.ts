import { describe, expect, test } from "bun:test"
import type { FormField } from "@opencode/client/promise"
import { goArmAnswer, goOnboardingArm, goOnboardingArmFor, goOnboardingEnabled, type GoArm } from "./arm"

const installIDIn = (arm: GoArm) => {
  for (let index = 0; index < 100; index++) {
    const id = `test-install-${index}`

    if (goOnboardingArm(id) === arm) return id
  }

  throw new Error(`No test install id buckets to ${arm}`)
}

const on = installIDIn("on")

const off = installIDIn("off")

describe("goOnboardingArm", () => {
  test("buckets an install the same way on every read", () => {
    expect(goOnboardingArm(on)).toBe("on")
    expect(goOnboardingArm(off)).toBe("off")
    expect(Array.from({ length: 20 }, () => goOnboardingArm(on))).toEqual(Array(20).fill("on"))
  })

  test("splits many install ids about half and half", () => {
    const ids = Array.from({ length: 10_000 }, (_, index) => `install-${index}`)
    const treatment = ids.filter((id) => goOnboardingArm(id) === "on").length

    expect(treatment / ids.length).toBeGreaterThan(0.45)
    expect(treatment / ids.length).toBeLessThan(0.55)
  })
})

describe("goOnboardingEnabled", () => {
  test("needs Desktop, an answered kill switch, and this install in the treatment arm", () => {
    expect(goOnboardingEnabled(true, false, on)).toBe(true)
    expect(goOnboardingEnabled(true, false, off)).toBe(false)
    expect(goOnboardingEnabled(true, false, undefined)).toBe(false)
  })

  test("fails closed while the kill switch is unresolved, so a rollback can't show the surfaces before the flag list answers", () => {
    expect(goOnboardingEnabled(true, undefined, on)).toBe(false)
    expect(goOnboardingEnabled(true, undefined, off)).toBe(false)
  })

  test("the remote kill switch forces the control arm's UI, even in the treatment arm", () => {
    expect(goOnboardingEnabled(true, true, on)).toBe(false)
    expect(goOnboardingEnabled(true, true, off)).toBe(false)
  })

  test("keeps web out of the experiment", () => {
    expect(goOnboardingEnabled(false, false, on)).toBe(false)
    expect(goOnboardingEnabled(false, undefined, on)).toBe(false)
  })

  test("reports no arm while the app isn't Desktop or the install id is still loading", () => {
    expect(goOnboardingArmFor(true, on)).toBe("on")
    expect(goOnboardingArmFor(true, off)).toBe("off")
    expect(goOnboardingArmFor(true, undefined)).toBeUndefined()
    expect(goOnboardingArmFor(false, on)).toBeUndefined()
  })
})

describe("goArmAnswer", () => {
  const form: ReadonlyArray<FormField> = [{ key: "arm", type: "string", hidden: true }]

  test("names the arm for a method whose form takes it, both arms included", () => {
    expect(goArmAnswer("on", form)).toEqual({ arm: "on" })
    expect(goArmAnswer("off", form)).toEqual({ arm: "off" })
  })

  test("sends nothing when the method has no arm field, so an older server never sees it", () => {
    expect(goArmAnswer("on", [{ key: "server", type: "string" }])).toBeUndefined()
    expect(goArmAnswer("on", undefined)).toBeUndefined()
  })

  test("sends nothing while the app has no arm", () => {
    expect(goArmAnswer(undefined, form)).toBeUndefined()
  })
})

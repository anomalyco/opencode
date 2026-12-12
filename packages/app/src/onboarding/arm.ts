import type { FormField } from "@opencode/client/promise"
import { uuid } from "@opencode/util/uuid"
import { Schema } from "effect"
import { createEffect, createRoot, type Accessor } from "solid-js"
import { Persistence } from "@/runtime/persistence/schema"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { usePlatform, type Platform } from "@/runtime/platform/platform"
import { useServerFlag, useServerFlagsReady } from "@/runtime/server/flag"

/** The A/B key mixed into the install id, so one install can sit in different arms in different experiments. */
export const GO_ONBOARDING_EXPERIMENT = "desktop-go-onboarding"

/** Where the app keeps its anonymous install id. Labs seed it to pin an arm before mount. */
export const GO_INSTALL_ID_KEY = "install.id"

/** The experiment's field on the OpenCode device-sign-in form. Console records it as `desktop_go_arm`. */
const ARM_FIELD = "arm"

export type GoArm = "on" | "off"

const InstallIDSchema = Persistence.struct({ id: Schema.String })

type InstallID = () => string | undefined

// One id for the app: two stores for one key could mint two ids and split one install across both arms.
let shared: InstallID | undefined

/**
 * Which arm this install is in, by a stable 50/50 split of the install id. Pure so a bucket can be checked from an id
 * alone; the app reads it through `useGoOnboardingArm`.
 */
export function goOnboardingArm(installID: string): GoArm {
  const bucket = `${installID}:${GO_ONBOARDING_EXPERIMENT}`
  let hash = 0x811c9dc5

  for (let index = 0; index < bucket.length; index++) {
    hash ^= bucket.charCodeAt(index)
    hash = Math.imul(hash, 0x01000193)
  }

  // An avalanche step, so the bit that picks the arm doesn't follow the low bits of the input.
  hash ^= hash >>> 16
  hash = Math.imul(hash, 0x21f0aaad)
  hash ^= hash >>> 15

  return (hash & 1) === 0 ? "on" : "off"
}

/**
 * The arm for this install, or nothing while the app isn't Desktop or the id hasn't loaded. The experiment covers
 * Desktop installs only: web keeps today's UI and is never bucketed or reported.
 */
export function goOnboardingArmFor(desktop: boolean, installID: string | undefined): GoArm | undefined {
  return desktop && installID ? goOnboardingArm(installID) : undefined
}

/**
 * Whether the new Go onboarding surfaces appear: Desktop, this install in the treatment arm, and a kill switch the
 * server has answered `false` for. `killed` is undefined until the flag list resolves, and a failed sync leaves it
 * unresolved, so neither shows the surfaces: a models.dev rollback can't fail open while the kill is unknown.
 */
export function goOnboardingEnabled(desktop: boolean, killed: boolean | undefined, installID: string | undefined) {
  return killed === false && goOnboardingArmFor(desktop, installID) === "on"
}

/**
 * The arm as a form answer for a method that declares it. A server from before the experiment has no such field, so
 * it never receives one it would reject.
 */
export function goArmAnswer(arm: GoArm | undefined, form: ReadonlyArray<FormField> | undefined) {
  if (!arm || !form?.some((field) => field.key === ARM_FIELD)) return

  return { arm }
}

/**
 * This install's arm, sent with device sign-in and checkout, or undefined while the app isn't Desktop or the id is
 * still loading. It is defined for both arms: the control arm reports itself too, so Console sees it on signup as
 * well as on checkout.
 */
export function useGoOnboardingArm(): Accessor<GoArm | undefined> {
  const platform = usePlatform()
  const installID = useInstallID(platform)

  return () => goOnboardingArmFor(platform.platform === "desktop", installID?.())
}

/**
 * Whether the new Go onboarding surfaces show. One gate for the card, the Go row and the free-limit subscribe. The
 * remote kill switch forces the control arm's UI while the arm a client reports stays unchanged.
 */
export function useGoOnboardingEnabled(directory?: Accessor<string | undefined>): Accessor<boolean> {
  const platform = usePlatform()
  const ready = useServerFlagsReady(directory)
  const killed = useServerFlag("desktop_go_onboarding_kill", directory)
  const installID = useInstallID(platform)

  return () => goOnboardingEnabled(platform.platform === "desktop", ready() ? killed() : undefined, installID?.())
}

/** Desktop only: web never mints an install id, so it stays out of the experiment entirely. */
function useInstallID(platform: Platform) {
  if (platform.platform !== "desktop") return

  return (shared ??= createRoot(() => openInstallID(platform)))
}

function openInstallID(platform: Platform): InstallID {
  const [state, setState, , ready] = persisted(Persist.global(GO_INSTALL_ID_KEY), InstallIDSchema, { id: "" }, platform)

  createEffect(() => {
    if (!ready() || state.id) return
    setState("id", uuid())
  })

  return () => (ready() ? state.id || undefined : undefined)
}

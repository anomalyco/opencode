import { app } from "electron"
import { Predicate } from "effect"
import { windowBootstrapArgument, type WindowBootstrap, type WindowKind } from "../../shared/window-bootstrap"
import { FIRST_LAUNCH_ONBOARDING_COMPLETE_KEY } from "../storage/keys"
import { getStore } from "../storage/store"

type WindowBootstrapOptions = {
  kind?: WindowKind
  initialUrl?: string
}

// The settings store is already in memory when a window is created, so the renderer gets the
// answers its shell gate would otherwise ask for over IPC. A fresh install has no onboarding
// decision yet; the renderer asks once the layers have made one.
export function windowBootstrap(id: string, options?: WindowBootstrapOptions): WindowBootstrap {
  if (options?.kind === "settings") {
    return {
      id,
      kind: "settings",
      initialUrl: options.initialUrl,
      firstLaunchPending: false,
      packaged: app.isPackaged,
    }
  }

  const complete = getStore().get(FIRST_LAUNCH_ONBOARDING_COMPLETE_KEY)

  return {
    id,
    firstLaunchPending: Predicate.isBoolean(complete) ? !complete : undefined,
    packaged: app.isPackaged,
  }
}

export function windowArguments(id: string, options?: WindowBootstrapOptions) {
  return [windowBootstrapArgument(windowBootstrap(id, options))]
}

import { useQueryClient } from "@tanstack/solid-query"
import { createContext, createSignal, onCleanup, untrack, useContext, type ParentProps } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { ServerConnection } from "@/runtime/server/registry"
import { useGlobal } from "@/runtime/server/runtime"
import { errorMessage } from "@/shell/layout/helpers"
import { showToast } from "@/shell/notifications/toast"
import { patchSessionTitleCache } from "./rename-session"
import {
  createSessionTitleRegenerateState,
  selectSessionTitleRegenerating,
  transitionSessionTitleRegenerate,
  type SessionTitleRegenerateEffect,
  type SessionTitleRegenerateEvent,
  type SessionTitleRegenerateTarget,
} from "./regenerate-title-machine"

export type SessionTitleRegenerator = {
  readonly regenerate: (target: SessionTitleRegenerateTarget) => void
  readonly regenerating: (target: SessionTitleRegenerateTarget) => boolean
}

const NOOP_REGENERATOR: SessionTitleRegenerator = {
  regenerate() {},
  regenerating: () => false,
}

const SessionTitleRegeneratorContext = createContext<SessionTitleRegenerator>()

/** Runs AI title regenerations for its owner's lifetime; mounted once at the app root so unmounts never abort them. */
export function createSessionTitleRegenerator(): SessionTitleRegenerator {
  const global = useGlobal()
  const language = useLanguage()
  const queryClient = useQueryClient()
  const [state, setState] = createSignal(createSessionTitleRegenerateState())
  const runs = new Map<number, { controller: AbortController; timer: ReturnType<typeof setTimeout> }>()

  const clearRun = (attempt: number) => {
    const active = runs.get(attempt)

    if (!active) return
    clearTimeout(active.timer)
    runs.delete(attempt)
  }

  const dispatch = (event: SessionTitleRegenerateEvent) => {
    const previous = untrack(state)
    const next = transitionSessionTitleRegenerate(previous, event)

    if (next.state !== previous) setState(next.state)
    next.effects.forEach((effect) =>
      Promise.try(() => run(effect)).catch((cause: unknown) => console.error("[session.regenerateTitle]", cause)),
    )
  }

  function run(effect: SessionTitleRegenerateEffect) {
    if (effect.type === "regenerate.run") {
      const ctx = untrack(() => global.serverCtx(effect.target.server))

      if (!ctx) return dispatch({ type: "regenerate.failed", attempt: effect.attempt, target: effect.target })

      const previousTitle =
        untrack(() => ctx.data.session.get(effect.target.sessionID)?.title) ?? effect.target.previousTitle

      const controller = new AbortController()

      const timer = setTimeout(
        () =>
          dispatch({
            type: "regenerate.timed-out",
            attempt: effect.attempt,
            target: effect.target,
            previousTitle,
          }),
        effect.timeoutMs,
      )

      runs.set(effect.attempt, { controller, timer })

      void Promise.try(() =>
        ctx.sdk.api.session.update({ sessionID: effect.target.sessionID, title: "" }, { signal: controller.signal }),
      ).then(
        () => {
          clearRun(effect.attempt)
          dispatch({
            type: "regenerate.succeeded",
            attempt: effect.attempt,
            target: effect.target,
            previousTitle,
          })
        },
        (cause: unknown) => {
          clearRun(effect.attempt)

          if (controller.signal.aborted) return
          dispatch({
            type: "regenerate.failed",
            attempt: effect.attempt,
            target: effect.target,
            message: errorMessage(cause, ""),
          })
        },
      )

      return
    }

    if (effect.type === "regenerate.abort") {
      const active = runs.get(effect.attempt)

      if (!active) return
      clearTimeout(active.timer)
      active.controller.abort()
      runs.delete(effect.attempt)

      return
    }

    if (effect.type === "session.refresh") {
      const ctx = untrack(() => global.serverCtx(effect.target.server))

      const conn = untrack(() =>
        global.servers.list().find((item) => ServerConnection.key(item) === effect.target.server),
      )

      const failToast = () =>
        showToast({
          variant: "error",
          title: language.t("toast.session.regenerateTitle.failed.title"),
          description: language.t("toast.session.regenerateTitle.failed.description"),
        })

      if (!ctx) {
        if (effect.outcome === "timed-out") failToast()

        return
      }

      // The HTTP response can beat the renamed event; refresh the session so the new title projects everywhere.
      ctx.data.session.invalidate(effect.target.sessionID)
      void Promise.try(() => ctx.data.session.sync(effect.target.sessionID))
        .then(() => {
          const updated = ctx.data.session.get(effect.target.sessionID)

          if (updated?.title !== undefined && conn)
            patchSessionTitleCache(queryClient, conn, effect.target.sessionID, updated.title)

          if (effect.outcome === "succeeded" && updated?.title === effect.previousTitle) {
            showToast({
              title: language.t("toast.session.regenerateTitle.unchanged.title"),
              description: language.t("toast.session.regenerateTitle.unchanged.description"),
            })

            return
          }

          if (effect.outcome === "timed-out" && (!updated?.title || updated.title === effect.previousTitle)) failToast()
        })
        .catch(() => {
          if (effect.outcome === "timed-out") failToast()
        })

      return
    }

    showToast({
      variant: "error",
      title: language.t("toast.session.regenerateTitle.failed.title"),
      description: effect.message || language.t("toast.session.regenerateTitle.failed.description"),
    })
  }

  onCleanup(() => dispatch({ type: "disposed" }))

  return {
    regenerate: (target) => dispatch({ type: "regenerate.requested", target }),
    regenerating: (target) => selectSessionTitleRegenerating(state(), target),
  }
}

export function SessionTitleRegeneratorProvider(props: ParentProps) {
  const value = createSessionTitleRegenerator()

  return (
    <SessionTitleRegeneratorContext.Provider value={value}>{props.children}</SessionTitleRegeneratorContext.Provider>
  )
}

export function useSessionTitleRegenerator(): SessionTitleRegenerator {
  return useContext(SessionTitleRegeneratorContext) ?? NOOP_REGENERATOR
}

import { Show } from "solid-js"
import { DialogLabRuntime } from "@/lab/dialog-runtime"
import { SessionFreeLimitPanel } from "./free-limit-panel"
import { RecoverySession, RestoredComposer } from "./recovery-lab"

type Args = {
  reset: "today" | "tomorrow" | "unknown"
  paid: boolean
  goOnboarding: boolean
  killed: boolean
  arm: "on" | "off"
  desktop: boolean
}

function LimitLab(props: Args) {
  const resetAt = () => {
    if (props.reset === "unknown") return null
    const at = new Date()

    if (props.reset === "tomorrow") at.setDate(at.getDate() + 1)

    return at.setHours(23, 59, 59, 999)
  }

  return (
    <RecoverySession>
      <Show when={props.paid} fallback={<SessionFreeLimitPanel resetAt={resetAt()} selection={() => undefined} />}>
        <RestoredComposer />
      </Show>
    </RecoverySession>
  )
}

export default {
  title: "OpenCode/Session/Free limit",
  id: "session-free-limit",
  args: { reset: "today", paid: false, goOnboarding: false, killed: false, arm: "on", desktop: false } satisfies Args,
  argTypes: { reset: { options: ["today", "tomorrow", "unknown"] }, arm: { options: ["on", "off"] } },
  render: (args: Args) => (
    <DialogLabRuntime
      flags={[...(args.goOnboarding ? ["go_onboarding"] : []), ...(args.killed ? ["desktop_go_onboarding_kill"] : [])]}
      arm={args.arm}
      desktop={args.desktop}
    >
      <LimitLab {...args} />
    </DialogLabRuntime>
  ),
}

export const LimitReached = {}

export const NextDayReset = { args: { reset: "tomorrow" } }

export const UnknownReset = { args: { reset: "unknown" } }

export const PaidProviderConnected = { args: { paid: true } }

/** With Go onboarding on Desktop, Subscribe to Go opens the in-app Go dialog instead of the website. */
export const GoOnboarding = { args: { goOnboarding: true, desktop: true } }

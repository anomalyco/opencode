import type { UsageLimitsInfo } from "@opencode/client/promise"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { createSignal, onMount } from "solid-js"
import { createLabFetch, createMemoryStorage, DialogLabRuntime } from "@/lab/dialog-runtime"
import { useLocal } from "@/providers/models/selection"
import type { Platform } from "@/runtime/platform/platform"
import { GoOnboardingView, openGoOnboarding } from "./go-dialog"
import { createGoMachine, type GoMachineState } from "./go-machine"

const context = createGoMachine({ windowID: "lab-window" })

const personal = { id: "wrk_personal", name: "Personal" }

const hour = 3_600_000

const meter = (hours: number) => ({ percent: 0, limited: false, resetsAt: Date.now() + hours * hour })

const usage: UsageLimitsInfo = {
  workspace: { ...personal, usageURL: "https://opencode.ai/console/wrk_personal/usage" },
  go: { rolling: meter(5), weekly: meter(7 * 24), monthly: meter(31 * 24) },
  budgets: [],
}

const checkout = { workspace: personal, startedAt: 0, focused: true, errors: 0 }

function DialogPage(props: { state: GoMachineState; signedIn?: string; model?: string }) {
  const dialog = useDialog()

  const open = () =>
    void dialog.show(() => (
      <GoOnboardingView state={props.state} signedIn={props.signedIn} model={props.model} on={() => undefined} />
    ))

  onMount(open)

  return (
    <div class="flex min-h-[560px] items-end justify-center">
      <Button variant="ghost-muted" onClick={open}>
        Open
      </Button>
    </div>
  )
}

const page = (state: GoMachineState, extra: { signedIn?: string; model?: string } = {}) => ({
  render: () => (
    <DialogLabRuntime>
      <DialogPage state={state} signedIn={extra.signedIn} model={extra.model} />
    </DialogLabRuntime>
  ),
})

export default {
  title: "App/Onboarding/Go",
  id: "app-go-onboarding",
  parameters: { layout: "fullscreen" },
}

export const Intro = page(context)

export const IntroSignedIn = page(context, { signedIn: "Personal" })

export const SigningIn = page({ ...context, type: "signing-in", startedAt: 0, nullRetries: 0 })

export const Checkout = page({ ...context, type: "checkout", ...checkout })

export const CheckoutSlow = page({ ...context, type: "slow", ...checkout })

export const CheckoutStalled = page({ ...context, type: "stalled", ...checkout })

export const NotAdmin = page({ ...context, type: "not-admin", workspace: { id: "wrk_acme", name: "Acme" } })

export const Failed = page({ ...context, type: "failed", workspace: personal, retryFrom: "check" })

export const Active = page(
  {
    ...context,
    type: "active",
    workspace: personal,
    usage,
    model: { providerID: "opencode-go", modelID: "kimi-k3" },
    needsModelChoice: false,
  },
  { model: "Kimi K3" },
)

export const ActiveChooseModel = page({
  ...context,
  type: "active",
  workspace: personal,
  usage,
  needsModelChoice: true,
})

type Driven = "signed-out" | "browser-failed" | "signed-in"

// The driven dialog against the Lab server: usage limits answer from `paid`, so a test can finish checkout.
function DrivenLab(props: { scenario: Driven }) {
  const [paid, setPaid] = createSignal(false)
  const [opened, setOpened] = createSignal("")

  const limits = () =>
    props.scenario === "signed-in" ? { ...usage, go: paid() ? usage.go : undefined } : null

  const platform: Platform = {
    platform: "desktop",
    os: "macos",
    windowID: "lab-window",
    openDirectoryPickerDialog: async () => null,
    openExternal(url) {
      setOpened(url)
    },
    openBrowser: async () => props.scenario !== "browser-failed",
    restart: async () => {},
    notify: async () => {},
    storage: createMemoryStorage(),
    fetch: Object.assign((input: RequestInfo | URL, init?: RequestInit) => createLabFetch({ usageLimits: limits(), flags: ["go_onboarding"] })(input, init), {
      preconnect: globalThis.fetch.preconnect,
    }),
  }

  return (
    <DialogLabRuntime platform={platform} flags={["go_onboarding"]} arm="on">
      <DrivenPage onPay={() => setPaid(true)} opened={opened} />
    </DialogLabRuntime>
  )
}

function DrivenPage(props: { onPay: () => void; opened: () => string }) {
  const dialog = useDialog()
  const local = useLocal()

  const open = () => openGoOnboarding(dialog, { selection: local.model })

  onMount(() => {
    local.model.set({ providerID: "opencode", modelID: "big-pickle" })
    open()
  })

  return (
    <div class="flex min-h-[560px] flex-col items-center justify-end gap-2">
      <span data-testid="go-lab-model">{local.model.current()?.name}</span>
      <span data-testid="go-lab-opened">{props.opened()}</span>
      <Button variant="ghost-muted" data-testid="go-lab-pay" onClick={() => props.onPay()}>
        Pay in Console
      </Button>
      <Button variant="ghost-muted" onClick={open}>
        Open
      </Button>
    </div>
  )
}

const driven = (scenario: Driven) => ({ render: () => <DrivenLab scenario={scenario} /> })

/** The dialog with its driver, signed out. */
export const Driven = driven("signed-out")

/** Signed out, and the browser doesn't open for sign-in. */
export const DrivenBrowserFailed = driven("browser-failed")

/** Signed in to a workspace without Go; Pay in Console turns Go on. */
export const DrivenSignedIn = driven("signed-in")

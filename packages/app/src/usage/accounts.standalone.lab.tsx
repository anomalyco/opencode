import type { UsageLimitsAccount } from "@opencode/client/promise"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { onMount } from "solid-js"
import { AccountsDialogContent } from "./accounts-dialog"
import { allAccounts, fixtures, viaConsole } from "./accounts.fixtures"

function AccountsLab(props: { accounts: UsageLimitsAccount[]; providerID?: string }) {
  const dialog = useDialog()

  const open = () =>
    void dialog.show(() => (
      <AccountsDialogContent accounts={props.accounts} providerID={props.providerID} onSwitchModel={() => {}} />
    ))

  onMount(open)

  return (
    <div class="flex min-h-[560px] items-end justify-center">
      <Button variant="ghost-muted" onClick={open}>
        Usage
      </Button>
    </div>
  )
}

export default {
  title: "App/Dialogs/Usage (every provider, POC)",
  id: "app-dialog-usage-accounts",
}

export const EveryProvider = {
  render: () => <AccountsLab accounts={allAccounts()} providerID="litellm" />,
}

export const LiteLLM = {
  render: () => <AccountsLab accounts={[fixtures.litellm("ok")]} providerID="litellm" />,
}

export const LiteLLMSoftBudget = {
  render: () => <AccountsLab accounts={[fixtures.litellm("soft")]} providerID="litellm" />,
}

export const LiteLLMTeamReached = {
  render: () => <AccountsLab accounts={[fixtures.litellm("reached"), fixtures.chatgpt()]} providerID="litellm" />,
}

export const Subscriptions = {
  render: () => (
    <AccountsLab accounts={[fixtures.go(100), fixtures.chatgpt(), fixtures.copilot()]} providerID="opencode-go" />
  ),
}

/** LiteLLM behind the Console workspace: Console's own budgets and the gateway key's, in one account. */
export const ViaConsole = {
  render: () => <AccountsLab accounts={[viaConsole(), fixtures.go()]} providerID="acme-litellm" />,
}

/** The gateway key's budget runs out for everyone, though the member's own Console budgets have room. */
export const ViaConsoleGatewayReached = {
  render: () => <AccountsLab accounts={[viaConsole("reached"), fixtures.go()]} providerID="acme-litellm" />,
}

/** Signed in to LiteLLM directly with company SSO and to Console too: two accounts, each with its own limits. */
export const DirectAndConsole = {
  render: () => <AccountsLab accounts={[fixtures.litellm("ok"), viaConsole(), fixtures.go()]} providerID="litellm" />,
}

import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { useLanguage } from "@/runtime/i18n/language"
import type { useModelTests } from "./model-test"

type ModelProvider = { id: string; name: string }

/**
 * The two controls in a provider's header: test every model the config lists for the provider, and open the provider's
 * live model list to add or remove models. The test asks for real, minimal responses.
 */
export function ProviderActions(props: {
  provider: ModelProvider
  tests: ReturnType<typeof useModelTests>
  /** Model IDs the global config lists for this provider. */
  configured: () => ReadonlySet<string>
  onSettings: () => void
}) {
  const language = useLanguage()
  const testable = () => props.configured().size > 0

  return (
    <div class="provider-model-actions">
      <IconButton
        variant="ghost-muted"
        size="small"
        icon={<Icon name="flask" />}
        aria-label={language.t("settings.models.test.provider", { provider: props.provider.name })}
        title={language.t("settings.models.test.provider", { provider: props.provider.name })}
        disabled={!testable() || props.tests.busy()}
        onClick={() =>
          props.tests.run([...props.configured()].map((modelID) => ({ providerID: props.provider.id, modelID })))
        }
      />
      <IconButton
        variant="ghost-muted"
        size="small"
        icon={<Icon name="settings-gear" />}
        aria-label={language.t("settings.models.providerSettings", { provider: props.provider.name })}
        title={language.t("settings.models.providerSettings", { provider: props.provider.name })}
        onClick={props.onSettings}
      />
    </div>
  )
}

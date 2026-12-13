import { Icon } from "@opencode/ui/icon"
import { Loader } from "@opencode/ui/loader"
import { Show } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import type { ModelTestResult } from "./model-test-machine"

/**
 * A model test's state next to the model's name: a loader while it runs, then a check or a cross. The failure keeps
 * its message in the accessible label and the tooltip, so the row can also print it separately.
 */
export function ModelTestIndicator(props: { running: boolean; result?: ModelTestResult }) {
  const language = useLanguage()

  const label = () => {
    const result = props.result
    if (result?.type === "passed") return language.t("settings.models.test.passed")
    if (result?.type === "failed") return result.message
    return undefined
  }

  return (
    <Show
      when={props.running}
      fallback={
        <Show when={props.result}>
          {(result) => (
            <span
              class="model-test-indicator"
              data-state={result().type}
              title={label()}
              aria-label={label()}
              role="img"
            >
              <Icon name={result().type === "passed" ? "circle-check" : "circle-x"} />
            </span>
          )}
        </Show>
      }
    >
      <Loader class="model-test-indicator" aria-hidden="true" />
    </Show>
  )
}

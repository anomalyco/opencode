import { For, type JSX } from "solid-js"
import { SlotScope } from "./Slot"

const languages = [
  { id: "typescript", label: "TypeScript" },
  { id: "rust", label: "Rust" },
  { id: "blood", label: "Blood" },
] as const

// A synced SDK language selector (TypeScript, Rust, Blood) using the plan-tabs styling and
// keyboard handling in client.ts. Switching updates every LangTabs and LangSwitch with the same
// syncKey, persists in localStorage, and keeps the optional URL query param in step.
export function LangTabs(props: {
  id: string
  label: string
  syncKey: string
  param?: string
  children?: JSX.Element
}) {
  return (
    <div data-component="plan-tabs" data-plan-tabs data-sync-key={props.syncKey} data-url-param={props.param}>
      <div role="tablist" aria-label={props.label}>
        <For each={languages}>
          {(lang, index) => (
            <button
              type="button"
              role="tab"
              id={`${props.id}-tab-${lang.id}`}
              aria-controls={`${props.id}-panel-${lang.id}`}
              aria-selected={index() === 0 ? "true" : "false"}
              tabindex={index() === 0 ? 0 : -1}
              data-plan-tab={lang.id}
              data-funnel={`lang-tab:${lang.id}`}
            >
              {lang.label}
            </button>
          )}
        </For>
      </div>
      <For each={languages}>
        {(lang, index) => (
          <div
            role="tabpanel"
            id={`${props.id}-panel-${lang.id}`}
            aria-labelledby={`${props.id}-tab-${lang.id}`}
            hidden={index() !== 0}
            data-plan-panel={lang.id}
          >
            <SlotScope name={lang.id}>{props.children}</SlotScope>
          </div>
        )}
      </For>
    </div>
  )
}

// Per-section panels driven by a LangTabs with the same syncKey, without repeating the tab bar or
// wrapping section headings so the Contents rail stays free of duplicates.
export function LangSwitch(props: { syncKey: string; children?: JSX.Element }) {
  return (
    <div data-sync-panels={props.syncKey}>
      <For each={languages}>
        {(lang, index) => (
          <div hidden={index() !== 0} data-plan-panel={lang.id}>
            <SlotScope name={lang.id}>{props.children}</SlotScope>
          </div>
        )}
      </For>
    </div>
  )
}

import { For, type JSX } from "solid-js"
import { SlotScope } from "./Slot"

const languages = [
  { id: "typescript", label: "TypeScript" },
  { id: "effect", label: "Effect" },
  { id: "rust", label: "Rust" },
  { id: "blood", label: "Blood" },
] as const

// The page's SDK language: a tab row that pins under the docs header on wide screens (docs.css) and
// drives every LangSwitch with the same syncKey. The choice is kept in localStorage and, with
// `param`, in the URL (client.ts). The LangSwitch with `id={syncKey}` holds its tab panels.
export function LangTabs(props: { label: string; syncKey: string; param?: string }) {
  return (
    <div data-component="lang-tabs" data-plan-tabs data-sync-key={props.syncKey} data-url-param={props.param}>
      <div role="tablist" aria-label={props.label}>
        <For each={languages}>
          {(lang, index) => (
            <button
              type="button"
              role="tab"
              id={`${props.syncKey}-tab-${lang.id}`}
              aria-controls={`${props.syncKey}-panel-${lang.id}`}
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
    </div>
  )
}

// One section's content per language. Headings stay outside, so Contents lists each once.
export function LangSwitch(props: { id?: string; syncKey: string; children?: JSX.Element }) {
  return (
    <div data-sync-panels={props.syncKey}>
      <For each={languages}>
        {(lang, index) => (
          <div
            role={props.id ? "tabpanel" : undefined}
            id={props.id && `${props.id}-panel-${lang.id}`}
            aria-labelledby={props.id && `${props.id}-tab-${lang.id}`}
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

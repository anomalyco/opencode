import type { UsageLimitsGoogle } from "@opencode/client/promise"
import { Menu } from "@opencode/ui/menu"
import { Show } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { ModelShareBreakdown, Track } from "./dialog"
import { useUsageFormat } from "./format"
import { formatPercent, googleView, type UsageTone } from "./limits"
import "./go-meter.css"

const WIDTH = 26

const HEIGHT = 4

/**
 * The Google AI Ultra pooled monthly allowance on the model picker's Google AI Ultra header and Settings › Providers
 * row. Shows only the overall percentage in the trigger (or an unavailable label on failure), and opens the full
 * monthly bar, reset time and per-model share legend.
 */
export function GoogleMeter(props: { google: UsageLimitsGoogle; onViewAll: () => void }) {
  const language = useLanguage()
  const format = useUsageFormat()
  const view = () => googleView(props.google)

  const available = () => {
    const current = view()

    return current.status === "available" ? current : undefined
  }

  const status = () => {
    const current = available()

    if (!current) return language.t("usage.google.meter.unavailable")

    return language.t("usage.go.used", { percent: formatPercent(current.usedPercent) })
  }

  const state = () => available()?.tone ?? "unavailable"

  return (
    <Menu gutter={6} modal={false} placement="bottom-end">
      <Menu.Trigger
        as="button"
        type="button"
        data-slot="go-meter-trigger"
        data-state={state()}
        aria-label={language.t("usage.google.meter.label", { status: status() })}
      >
        <Show when={available()}>
          {(current) => <GoogleMeterBar usedPercent={current().usedPercent} tone={current().tone} />}
        </Show>
        <span class="truncate tabular-nums">{status()}</span>
      </Menu.Trigger>
      <Menu.Portal>
        <Menu.Content data-slot="go-meter-popover" data-owns-escape="">
          <Menu.Group>
            <Menu.GroupLabel>{language.t("usage.section.google")}</Menu.GroupLabel>
            <Show
              when={available()}
              fallback={
                <div class="px-3 pb-2 text-[12px] leading-4 text-v2-text-text-muted">
                  {language.t("usage.google.unavailable.title")}
                </div>
              }
            >
              {(available) => (
                <div role="presentation">
                  <div data-component="menu-v2-item" data-appearance="compact">
                    <span data-slot="menu-v2-item-content" class="normal-nums">
                      {language.t("usage.google.monthly")}
                    </span>
                    <span
                      data-slot="menu-v2-item-shortcut"
                      classList={{
                        "text-[var(--usage-warning)]!": available().tone === "warning",
                        "text-[var(--usage-reached)]!": available().tone === "danger",
                      }}
                    >
                      {language.t("usage.go.used", { percent: formatPercent(available().usedPercent) })}
                    </span>
                  </div>
                  <div class="flex flex-col gap-1.5 ps-3 pe-1.5 pb-2">
                    <Track fill={available().usedPercent / 100} tone={available().tone} />
                    <span class="text-[11px] leading-4 font-[530] tracking-[0.05px] text-v2-text-text-faint tabular-nums">
                      {language.t("usage.google.remaining", { percent: formatPercent(available().remainingPercent) })}
                      <Show when={available().resetsAt}>
                        {(at) => ` · ${language.t("usage.go.resetsIn", { duration: format.duration(at()) })}`}
                      </Show>
                    </span>
                    <Show when={available().models.length > 0}>
                      <div class="pt-1.5">
                        <ModelShareBreakdown models={available().models} compact />
                      </div>
                    </Show>
                  </div>
                </div>
              )}
            </Show>
          </Menu.Group>
          <Menu.Separator />
          <Menu.Item onSelect={props.onViewAll}>{language.t("usage.go.viewAll")}</Menu.Item>
        </Menu.Content>
      </Menu.Portal>
    </Menu>
  )
}

function GoogleMeterBar(props: { usedPercent: number; tone: UsageTone }) {
  const filled = () => {
    if (props.usedPercent <= 0) return 0

    return Math.max(1, Math.round((Math.min(100, props.usedPercent) / 100) * WIDTH))
  }

  return (
    <svg data-slot="go-meter-bars" width={WIDTH} height={HEIGHT} viewBox={`0 0 ${WIDTH} ${HEIGHT}`} aria-hidden="true">
      <g data-tone={props.tone}>
        <rect data-slot="go-meter-dash" x="0" y="0" width={WIDTH} height={HEIGHT} />
        <rect data-slot="go-meter-dash" data-filled="" x="0" y="0" width={filled()} height={HEIGHT} />
      </g>
    </svg>
  )
}
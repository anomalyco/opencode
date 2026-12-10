import { Menu } from "@opencode/ui/menu"
import { For, Show } from "solid-js"
import { Track } from "./dialog"
import { useUsageFormat } from "./format"
import { tightest, windows, type LimitRow } from "./accounts"
import { useLimitText } from "./accounts-dialog"
import { useLanguage } from "@/runtime/i18n/language"
import "./go-meter.css"

const DASHES = 7

const WIDTH = DASHES * 4 - 2

const DASH_HEIGHT = 4

const HEIGHT = DASH_HEIGHT + 4

/**
 * Any provider's usage on its header in the model picker: the Go meter, generalised. Windowed
 * plans (Go, ChatGPT, Claude) keep the dashed-over-solid bars; budgets (LiteLLM, OpenRouter, Console) show one bar and
 * the dollars left. The menu lists every limit and opens the Usage dialog.
 */
export function AccountMeter(props: { title: string; limits: readonly LimitRow[]; onViewAll: () => void }) {
  const format = useUsageFormat()
  const language = useLanguage()
  const text = useLimitText()
  const top = () => tightest(props.limits)
  const pair = () => windows(props.limits)

  const status = () => {
    const row = top()

    if (!row) return ""

    if (row.state === "limited" && row.limit.resetsAt !== undefined)
      return language.t("usage.go.meter.resets", { time: format.clock(row.limit.resetsAt) })

    return text.status(row)
  }

  return (
    <Show when={top()}>
      {(row) => (
        <Menu gutter={6} modal={false} placement="bottom-end">
          <Menu.Trigger
            as="button"
            type="button"
            data-slot="go-meter-trigger"
            data-state={row().state === "limited" ? "limited" : "used"}
            aria-label={language.t("usage.accounts.meter.label", { provider: props.title, status: status() })}
          >
            <Show when={pair()} fallback={<SingleBar row={row()} />}>
              {(value) => <WindowBars short={value()[0]} long={value()[1]} />}
            </Show>
            <span class="truncate tabular-nums">{status()}</span>
          </Menu.Trigger>
          <Menu.Portal>
            <Menu.Content data-slot="go-meter-popover" data-owns-escape="">
              <Menu.Group>
                <Menu.GroupLabel>{props.title}</Menu.GroupLabel>
                <For each={props.limits}>
                  {(item) => (
                    <div role="presentation">
                      <div data-component="menu-v2-item" data-appearance="compact">
                        <span data-slot="menu-v2-item-content" class="normal-nums">
                          {item.limit.name}
                          <Show when={item.limit.setBy}>
                            {(by) => <span class="text-v2-text-text-faint"> · {by()}</span>}
                          </Show>
                        </span>
                        <span
                          data-slot="menu-v2-item-shortcut"
                          classList={{ "text-[var(--usage-reached)]!": item.state === "limited" }}
                        >
                          {text.status(item)}
                        </span>
                      </div>
                      <div class="flex flex-col gap-1.5 ps-3 pe-1.5 pb-2">
                        <Track fill={item.fill} reached={item.state === "limited"} />
                        <span class="text-[11px] leading-4 font-[530] tracking-[0.05px] text-v2-text-text-faint">
                          {text.detail(item)}
                        </span>
                      </div>
                    </div>
                  )}
                </For>
              </Menu.Group>
              <Menu.Separator />
              <Menu.Item onSelect={props.onViewAll}>{language.t("usage.go.viewAll")}</Menu.Item>
            </Menu.Content>
          </Menu.Portal>
        </Menu>
      )}
    </Show>
  )
}

function WindowBars(props: { short: LimitRow; long: LimitRow }) {
  const filled = () => (props.short.fill > 0 ? Math.max(1, Math.round(props.short.fill * DASHES)) : 0)

  return (
    <svg data-slot="go-meter-bars" width={WIDTH} height={HEIGHT} viewBox={`0 0 ${WIDTH} ${HEIGHT}`} aria-hidden="true">
      <g data-limited={props.short.state === "limited" ? "" : undefined}>
        <For each={Array.from({ length: DASHES }, (_, index) => index)}>
          {(index) => (
            <rect
              data-slot="go-meter-dash"
              data-filled={index < filled() ? "" : undefined}
              x={index * 4}
              y="0"
              width="2"
              height={DASH_HEIGHT}
            />
          )}
        </For>
      </g>
      <g data-limited={props.long.state === "limited" ? "" : undefined}>
        <rect data-slot="go-meter-dash" x="0" y={HEIGHT - 2} width={WIDTH} height="2" />
        <rect
          data-slot="go-meter-dash"
          data-filled=""
          x="0"
          y={HEIGHT - 2}
          width={Math.round(props.long.fill * WIDTH)}
          height="2"
        />
      </g>
    </svg>
  )
}

function SingleBar(props: { row: LimitRow }) {
  return (
    <svg data-slot="go-meter-bars" width={WIDTH} height={HEIGHT} viewBox={`0 0 ${WIDTH} ${HEIGHT}`} aria-hidden="true">
      <g data-limited={props.row.state === "limited" ? "" : undefined}>
        <rect data-slot="go-meter-dash" x="0" y={(HEIGHT - 4) / 2} width={WIDTH} height="4" />
        <rect
          data-slot="go-meter-dash"
          data-filled=""
          x="0"
          y={(HEIGHT - 4) / 2}
          width={Math.round(props.row.fill * WIDTH)}
          height="4"
        />
      </g>
    </svg>
  )
}

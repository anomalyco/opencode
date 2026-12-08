import type { SessionStatsInfo } from "@opencode/client"
import { TokenUsage } from "@opencode/schema/token-usage"
import { activityCalendar } from "@opencode/util/activity-calendar"
import { TextAttributes } from "@opentui/core"
import { useTerminalDimensions } from "@opentui/solid"
import { createMemo, createResource, createSignal, For, Show } from "solid-js"
import { useClient } from "../context/client"
import { Keymap } from "../context/keymap"
import { useTheme } from "../context/theme"
import { tint } from "../theme/color"
import { statsNumber } from "../feature-plugins/system/stats-data"

export function HomeActivity() {
  const client = useClient()
  const keymap = Keymap.use()
  const theme = useTheme()
  const dimensions = useTerminalDimensions()
  const currentYear = new Date().getFullYear()
  const [year, setYear] = createSignal(currentYear)
  const [stats] = createResource(year, (value) =>
    client.api.experimental.session.stats({
      from: new Date(value, 0, 1).getTime(),
      to: value === currentYear ? undefined : new Date(value + 1, 0, 1).getTime(),
      timezone: Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC",
      tools: "none",
    }),
  )
  const width = () => Math.max(24, Math.min(75, dimensions().width - (dimensions().width < 44 ? 2 : 4)))
  const calendar = createMemo(() => {
    const value = stats()
    if (!value) return
    return activityCalendar({
      activity: value.activity,
      from: value.range.from,
      to: value.range.to,
      maxWeeks: Math.floor((width() - 4) / 2),
    })
  })
  const shades = createMemo(() => [
    theme.text.muted,
    ...[0.3, 0.5, 0.75, 1].map((alpha) => tint(theme.background.base, theme.categorical[0][200], alpha)),
  ])

  return (
    <box width={width()} flexDirection="column" flexShrink={0}>
      <Show when={!stats.error} fallback={<text fg={theme.text.muted}>Could not load activity</text>}>
        <Show when={stats()} fallback={<text fg={theme.text.muted}>Gathering your activity…</text>}>
          {(value) => <Activity stats={value()} />}
        </Show>
      </Show>
    </box>
  )

  function Activity(props: { stats: SessionStatsInfo }) {
    return (
      <>
        <box width="100%" flexDirection="row" justifyContent="space-between">
          <text fg={theme.text.base} attributes={TextAttributes.BOLD}>
            {statsNumber(TokenUsage.total(props.stats.tokens))} tokens in {year()}
          </text>
          <box flexDirection="row" gap={1}>
            <text fg={theme.text.action.primary.base} onMouseUp={() => setYear((value) => value - 1)}>
              ‹
            </text>
            <text fg={theme.text.muted}>{year()}</text>
            <text
              fg={year() < currentYear ? theme.text.action.primary.base : theme.text.muted}
              onMouseUp={() => setYear((value) => Math.min(currentYear, value + 1))}
            >
              ›
            </text>
            <text fg={theme.text.action.primary.base} onMouseUp={() => keymap.dispatch("stats.open")}>
              View /stats
            </text>
          </box>
        </box>
        <text fg={theme.text.muted}>
          {props.stats.sessions.toLocaleString("en-US")} {props.stats.sessions === 1 ? "session" : "sessions"}
        </text>
        <Show when={calendar()} keyed>
          {(value) => (
            <box flexDirection="column" paddingTop={1}>
              <For each={[0, 1, 2, 3, 4, 5, 6]}>
                {(day) => (
                  <text selectable={false}>
                    <span style={{ fg: theme.text.muted }}>
                      {day === 1 ? "M " : day === 3 ? "W " : day === 5 ? "F " : "  "}
                    </span>
                    <For each={value.weeks}>
                      {(week) => (
                        <span style={{ fg: shades()[Math.max(0, week[day].level)] }}>
                          {week[day].level < 0 ? " " : week[day].level === 0 ? "·" : "■"}
                        </span>
                      )}
                    </For>
                  </text>
                )}
              </For>
            </box>
          )}
        </Show>
        <Show when={props.stats.models.length > 0}>
          <text fg={theme.text.muted} wrapMode="none">
            Tokens by model:{" "}
            {props.stats.models
              .slice(0, 3)
              .map((model) => `${model.model.id} ${statsNumber(TokenUsage.total(model.tokens))}`)
              .join(" · ")}
          </text>
        </Show>
      </>
    )
  }
}

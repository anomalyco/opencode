import { TextAttributes } from "@opentui/core"
import { DialogSelect, type DialogSelectOption } from "../ui/dialog-select"
import { createResource, createMemo, createSignal, Match, Switch } from "solid-js"
import { DIALOG_LIST_INSET, dialogWidth, useDialog } from "../ui/dialog"
import { useTheme } from "../context/theme"
import { errorMessage } from "../util/error"
import { Locale } from "../util/locale"
import { stringWidth } from "../util/string-width"
import { useTerminalDimensions } from "../util/terminal-dimensions"
import { useData } from "../context/data"
import type { LocationRef } from "@opencode/client"

export type DialogSkillProps = {
  location?: LocationRef
  onSelect: (skill: string) => void
}

export function DialogSkill(props: DialogSkillProps) {
  const dialog = useDialog()
  const data = useData()
  const theme = useTheme()
  const dimensions = useTerminalDimensions()
  dialog.setSize("large")

  const [loadError, setLoadError] = createSignal<unknown>()

  const [skills] = createResource(() =>
    Promise.resolve()
      .then(async () => {
        const current = data.location.skill.list(props.location)
        if (current) return current
        await data.location.skill.sync(props.location)
        return data.location.skill.list(props.location) ?? []
      })
      // Catch so the rejected resource never reaches the memo below: reading
      // skills() in an errored state re-throws and tears down the dialog.
      .catch((error) => {
        setLoadError(error)
        return undefined
      }),
  )

  const showError = createMemo(() => Boolean(loadError()))

  const options = createMemo<DialogSelectOption<string>[]>(() => {
    if (showError()) return []
    const list = skills() ?? []
    const maxWidth = Math.max(0, ...list.map((s) => s.name.length))
    // Matches DialogSelectRow's text width and Dialog/DialogSelect vertical bounds so short rows stay uncluttered and short terminals never overflow.
    const rowWidth = Math.min(dialogWidth("large"), Math.max(0, dimensions().width - 2)) - DIALOG_LIST_INSET * 2
    const listLimit = Math.floor(dimensions().height / 2) - 6
    const detailRows =
      dimensions().height - Math.ceil(dimensions().height / 4) - 7 - Math.min(list.length, Math.max(0, listLimit))
    const showDetail = rowWidth >= 10 && listLimit > 0 && detailRows > 0
    return list.map((skill) => {
      const title = skill.name.padEnd(maxWidth)
      const description = skill.description?.replace(/\s+/g, " ").trim() || undefined
      const clipped =
        description !== undefined && stringWidth(Locale.truncate(title, 61)) + 1 + stringWidth(description) > rowWidth
      return {
        title,
        description,
        detail: showDetail && clipped ? clampDetail(description, rowWidth, detailRows) : undefined,
        value: skill.id,
        onSelect: () => {
          props.onSelect(skill.id)
          dialog.clear()
        },
      }
    })
  })

  return (
    <DialogSelect
      title="Skills"
      options={options()}
      renderFilter={!showError() && !skills.loading}
      locked={showError() || skills.loading}
      emptyView={
        <Switch
          fallback={
            <box paddingLeft={DIALOG_LIST_INSET} paddingRight={DIALOG_LIST_INSET}>
              <text fg={theme.text.muted}>No skills available</text>
            </box>
          }
        >
          <Match when={showError()}>
            <box paddingLeft={DIALOG_LIST_INSET} paddingRight={DIALOG_LIST_INSET}>
              <text fg={theme.text.feedback.error.base} attributes={TextAttributes.BOLD}>
                Could not load skills
              </text>
              <text fg={theme.text.muted}>{errorMessage(loadError())}</text>
              <text fg={theme.text.muted}>Close and reopen Skills to try again.</text>
            </box>
          </Match>
          <Match when={skills.loading}>
            <box paddingLeft={DIALOG_LIST_INSET} paddingRight={DIALOG_LIST_INSET}>
              <text fg={theme.text.muted}>Loading skills…</text>
            </box>
          </Match>
        </Switch>
      }
      noMatchView={
        <box paddingLeft={DIALOG_LIST_INSET} paddingRight={DIALOG_LIST_INSET}>
          <text fg={theme.text.muted}>No skills found</text>
        </box>
      }
    />
  )
}

function clampDetail(text: string, width: number, maxLines: number) {
  const lines: string[] = []
  let rest = text
  while (rest.length > 0) {
    if (stringWidth(rest) <= width) return lines.length === 0 ? text : [...lines, rest].join("\n")
    if (lines.length === maxLines - 1) return [...lines, Locale.truncateWidth(rest, width)].join("\n")
    const fit = Locale.takeWidth(rest, width)
    const space = rest[fit.length] === " " ? fit.length : fit.lastIndexOf(" ")
    const split = space > 0 ? space : fit.length || 1
    lines.push(rest.slice(0, split).trimEnd())
    rest = rest.slice(split).trimStart()
  }
  return text
}

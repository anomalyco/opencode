import { useCommand } from "@/shell/commands/command"
import { useLanguage } from "@/runtime/i18n/language"
import { useSettingsSurface } from "./surface"
import type { SettingsRootTab } from "./surface"

export const settingsOpenCommand = { id: "settings.open", keybind: "mod+comma" }

export const settingsOpenWindowCommand = { id: "settings.openWindow" }

export function useSettingsDialog(defaultValue?: SettingsRootTab) {
  const settings = useSettingsSurface()

  return () => settings.open(defaultValue)
}

export function useSettingsCommand() {
  const command = useCommand()
  const language = useLanguage()
  const settings = useSettingsSurface()
  const show = useSettingsDialog()

  command.register("settings", () => [
    {
      ...settingsOpenCommand,
      title: language.t("command.settings.open"),
      category: language.t("command.category.settings"),
      onSelect: show,
    },
    ...(settings.canPopOut()
      ? [
          {
            ...settingsOpenWindowCommand,
            title: language.t("command.settings.openWindow"),
            category: language.t("command.category.settings"),
            onSelect: () => void settings.popOut(),
          },
        ]
      : []),
  ])

  return show
}

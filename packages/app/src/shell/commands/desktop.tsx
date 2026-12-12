import { useDialog } from "@opencode/ui/context/dialog"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { openIosAppDialog } from "@/shell/ios-dialog"
import { useCommand, type CommandOption } from "./command"

export const exportLogsCommand = { id: "logs.export" }
export const openIosCommand = { id: "ios.open" }

export function DesktopCommands() {
  const command = useCommand()
  const dialog = useDialog()
  const language = useLanguage()
  const platform = usePlatform()

  command.register("desktop", () => {
    const commands: CommandOption[] = [
      {
        ...openIosCommand,
        title: language.t("desktop.menu.ios"),
        category: language.t("command.category.settings"),
        onSelect: () => openIosAppDialog(dialog),
      },
    ]

    if (platform.platform !== "desktop" || !platform.exportDebugLogs) return commands
    commands.push({
      ...exportLogsCommand,
      title: language.t("command.logs.export"),
      category: language.t("command.category.settings"),
      onSelect: () => void platform.exportDebugLogs?.(),
    })

    return commands
  })

  return null
}

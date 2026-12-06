type ClientSlashCommand = {
  id: string
  trigger: string
  arguments?: boolean
  type: "builtin" | "custom"
}

export function parseSlashCommand(text: string) {
  if (!text.startsWith("/")) return
  const separator = text.search(/\s/)
  const name = text.slice(1, separator === -1 ? undefined : separator)

  return { name, input: separator === -1 ? "" : text.slice(separator).trim() }
}

export function parseClientSlashCommand(options: readonly ClientSlashCommand[], text: string) {
  const command = parseSlashCommand(text)

  if (!command) return
  const option = options.find((item) => item.type === "builtin" && item.trigger === command.name)

  if (!option) return

  // A built-in without arguments runs only as the exact `/<name>`, like selecting it from the list. Text after it stays
  // a prompt, and a custom command with the same name keeps the submit.
  if (!option.arguments) {
    if (command.input) return

    if (options.some((item) => item.type === "custom" && item.trigger === command.name)) return
  }

  return {
    id: option.id,
    input: command.input,
  }
}

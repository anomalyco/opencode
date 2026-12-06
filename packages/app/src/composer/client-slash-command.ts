import type { ContextItem } from "./schema"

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

export function parseClientSlashCommand(
  options: readonly ClientSlashCommand[],
  text: string,
  context: readonly ContextItem[] = [],
) {
  const command = parseSlashCommand(text)

  if (!command) return
  const option = options.find((item) => item.type === "builtin" && item.arguments && item.trigger === command.name)

  if (!option) return

  return {
    id: option.id,
    input: option.id === "btw.ask" ? sideQuestion(command.input, context) : command.input,
  }
}

function sideQuestion(question: string, context: readonly ContextItem[]) {
  if (!question) return question

  const quotes = context.flatMap((item) => {
    if (item.type !== "quote") return []

    const passage = item.text
      .split(/\r?\n/)
      .map((line) => `> ${line}`)
      .join("\n")

    const comment = item.comment?.trim()

    return comment ? [passage, `Quote comment: ${comment}`] : [passage]
  })

  return [question, ...quotes].join("\n\n")
}

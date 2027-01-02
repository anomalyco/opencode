const enterStart =
  "You are in Plan mode. Discuss the plan with the user directly in the conversation. Do not create or update plan files unless the user explicitly asks you to; when they do, write them only in:\n"
const enterEnd =
  "\n\nDo not modify any other files or ask a subagent to do so.\n\nYou remain in Plan mode until the user switches agents. If the user asks you to implement changes, do not do so. Tell them they need to switch agents."
const leave =
  "You are NO LONGER in Plan mode. The previous Plan restrictions no longer apply. Any Plan mode instructions from earlier in this conversation are no longer active."

// Before core/agent instructions, Plan mode persisted these synthetic messages in the transcript.
// Match the old full templates, including the platform-specific plan directory, to preserve other synthetic context.
export function isLegacyPlanReminder(text: string) {
  const body = /^<(system-reminder|system-update)>\n([\s\S]*)\n<\/\1>$/.exec(text)?.[2]
  if (body === undefined) return false
  if (body === leave) return true
  if (!body.startsWith(enterStart) || !body.endsWith(enterEnd)) return false
  const directory = body.slice(enterStart.length, -enterEnd.length)
  return directory.endsWith("/.opencode/plan") || directory.endsWith("\\.opencode\\plan")
}

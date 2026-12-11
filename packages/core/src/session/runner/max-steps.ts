/** Appended on an agent's last allowed step. The step attempt refuses any tool call except the turn's output tool. */
export const maxStepsPrompt = (outputTool?: string) =>
  [
    "The maximum number of steps for this agent has been reached.",
    outputTool === undefined
      ? "Do not call tools. Summarize in text what you accomplished, what remains, and what to do next."
      : `Do not call any tool except \`${outputTool}\`. Call \`${outputTool}\` now to return your result.`,
  ].join(" ")

export * as InteractiveTool from "./interactive-tool.js"

import type { ToolEditor } from "@opencode/plugin/effect/tool"
import type { Tool } from "@opencode/schema/tool"

// Only built-ins with a recovery path can opt in. Permission checks must precede all side effects.
// Replacing a built-in with a plugin of the same name must not inherit this guarantee.
const executors = new WeakSet<Tool.Execute>()

export function mark<T extends Tool.Execute>(execute: T): T {
  executors.add(execute)
  return execute
}

export const has = (execute: Tool.Execute) => executors.has(execute)

export function add<
  Input extends Tool.ValueSchema<any>,
  Output extends Tool.ValueSchema<any> | undefined = undefined,
  CMInput extends Tool.ValueSchema<any> = Input,
  CMOutput extends Tool.ValueSchema<any> | undefined = Output,
>(editor: ToolEditor, tool: Tool.Info<Input, Output, CMInput, CMOutput>) {
  mark(tool.execute)
  editor.add(tool)
}

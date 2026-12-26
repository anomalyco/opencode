import { Context } from "effect"

export const ServiceConfigDirectory = Context.Reference<string | undefined>("@opencode/cli/ServiceConfig/Directory", {
  defaultValue: () => undefined,
})

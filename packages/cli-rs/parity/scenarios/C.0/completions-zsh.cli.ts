import { defineCli } from "../../cli/run"
import { ownCommands } from "./own-commands"
import { ownFlags } from "./own-flags"

export default defineCli({ args: ["--completions", "zsh"], masks: [...ownFlags, ...ownCommands.zsh] })

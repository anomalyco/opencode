import { Plugin } from "@opencode/plugin/gui"
import en from "./i18n/en"

// Answers the server's `opencode.tabs` requests (`tools.opencode.tab.open`, `tab.close` and `session.create`).
export default Plugin.define({ i18n: { en } })

import { composeTest } from "../compose"
import { openSessionExecutionApp } from "./app"
import { sessionExecutionSimpleSlice } from "./simple"

export default composeTest({
  id: "session-execution-simple",
  description:
    "Simple model of Session Execution & Inbox: prompt admission, idempotent ID reuse, inbox cancel/mode toggle, resume to idle, and idle interruption",
  slice: sessionExecutionSimpleSlice,
  open: () => openSessionExecutionApp(),
  close: (app) => app.close(),
  restartWeight: 1,
})

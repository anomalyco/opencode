import { composeTest } from "../compose"
import { openSessionExecutionApp } from "./app"
import { sessionExecutionDetailedSlice } from "./detailed"

export default composeTest({
  id: "session-execution-detailed",
  description:
    "Detailed model of Session Execution & Inbox: cross-session ID conflicts, steer vs queue priority, multi-step tool call + mid-run steer, retryable/auth/non-retryable LLM errors, concurrent resume/wake coalescing, and shutdown restart recovery",
  slice: sessionExecutionDetailedSlice,
  open: () => openSessionExecutionApp(),
  close: (app) => app.close(),
  concurrency: 2,
  restartWeight: 2,
})

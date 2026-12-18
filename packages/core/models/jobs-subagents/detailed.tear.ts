import { composeTest } from "../compose"
import { openJobsSubagentsApp } from "./app"
import { jobsSubagentsDetailedSlice } from "./detailed"

export default composeTest({
  id: "jobs-subagents-detailed",
  description:
    "Detailed model of Background Jobs, Subagents & Wakeups: idempotent start, progress updates, quiet vs caller cancel, concurrent complete vs cancel, subagent ok/error/cancel delivery, subagent_join held reports on blocking inbox + recheck on cancelInbox, parent staged revert holding/resuming, multi-level SessionStopTree, and restart recovery",
  slice: jobsSubagentsDetailedSlice,
  open: () => openJobsSubagentsApp({ subagentJoin: true }),
  close: (app) => app.close(),
  concurrency: 2,
  restartWeight: 2,
})

import { composeTest } from "../compose"
import { openJobsSubagentsApp } from "./app"
import { jobsSubagentsSimpleSlice } from "./simple"

export default composeTest({
  id: "jobs-subagents-simple",
  description:
    "Simple model of Background Jobs, Subagents & Wakeups: job lifecycle, terminal immutability, JobTable/list consistency, subagent report delivery, and SessionStopTree",
  slice: jobsSubagentsSimpleSlice,
  open: () => openJobsSubagentsApp({ subagentJoin: false }),
  close: (app) => app.close(),
  restartWeight: 1,
})

import { composeTest } from "../compose"
import { openSessionHistoryApp } from "./app"
import { sessionHistoryDetailedSlice } from "./detailed"

export default composeTest({
  id: "session-history-detailed",
  description:
    "Detailed model of Session CRUD, revert/unrevert/commit, fork, move + interaction settlement, compaction, remove + cascade cleanup, concurrency, and restarts",
  slice: sessionHistoryDetailedSlice,
  open: () => openSessionHistoryApp(),
  close: (app) => app.close(),
  concurrency: 2,
  restartWeight: 2,
})

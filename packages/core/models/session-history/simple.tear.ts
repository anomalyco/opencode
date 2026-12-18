import { composeTest } from "../compose"
import { openSessionHistoryApp } from "./app"
import { sessionHistorySimpleSlice } from "./simple"

export default composeTest({
  id: "session-history-simple",
  description:
    "Simple model of Session CRUD, prompt admission/projection, archive/unarchive, remove, and persistence across restarts",
  slice: sessionHistorySimpleSlice,
  open: () => openSessionHistoryApp(),
  close: (app) => app.close(),
  restartWeight: 1,
})

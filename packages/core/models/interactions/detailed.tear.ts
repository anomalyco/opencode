import { composeTest } from "../compose"
import { openInteractionsApp } from "./app"
import { interactionsDetailedSlice } from "./detailed"

export default composeTest({
  id: "interactions-detailed",
  description: "Detailed model of Permission, Saved Rules, Form, Rpc, Settlement, Close, and Restart",
  slice: interactionsDetailedSlice,
  open: () => openInteractionsApp(),
  close: (app) => app.close(),
  concurrency: 2,
  restartWeight: 2,
})

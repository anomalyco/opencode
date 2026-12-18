import { composeTest } from "../compose"
import { openInteractionsApp } from "./app"
import { interactionsSimpleSlice } from "./simple"

export default composeTest({
  id: "interactions-simple",
  description: "Simple model of Permission, Form, and InteractionSettlement lifecycle",
  slice: interactionsSimpleSlice,
  open: () => openInteractionsApp(),
  close: (app) => app.close(),
  restartWeight: 1,
})

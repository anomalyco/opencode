import { composeTest } from "../compose"
import { openEventBusApp } from "./app"
import { eventBusSimpleSlice } from "./simple"

export default composeTest({
  id: "event-bus-simple",
  description: "High-level contract for durable/ephemeral Bus events, live listeners, and SpaceRows",
  slice: eventBusSimpleSlice,
  open: () => openEventBusApp(),
  close: (app) => app.close(),
  restartWeight: 2,
})

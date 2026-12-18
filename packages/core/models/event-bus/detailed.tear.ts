import { composeTest } from "../compose"
import { openEventBusApp } from "./app"
import { eventBusDetailedSlice } from "./detailed"

export default composeTest({
  id: "event-bus-detailed",
  description:
    "Thorough contract for Bus (durable/ephemeral/commit/batch/replay/log/reserve/subscribers), SpaceRows, and BlobStore under concurrency and restarts",
  slice: eventBusDetailedSlice,
  open: () => openEventBusApp(),
  close: (app) => app.close(),
  concurrency: 2,
  restartWeight: 2,
})

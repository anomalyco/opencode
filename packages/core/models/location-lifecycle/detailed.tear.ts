import { composeTest } from "../compose"
import { openLocationLifecycleApp } from "./app"
import { locationLifecycleDetailedSlice } from "./detailed"

export default composeTest({
  id: "location-lifecycle-detailed",
  description:
    "Detailed model of LocationServiceMap canonicalization, borrowers, in-flight races, boot failures, retain ref-counting, shutdown idempotency, LocationActivity, Instance.provide, concurrency, and restarts",
  slice: locationLifecycleDetailedSlice,
  open: () => openLocationLifecycleApp(),
  close: (app) => app.close(),
  concurrency: 2,
  restartWeight: 2,
})

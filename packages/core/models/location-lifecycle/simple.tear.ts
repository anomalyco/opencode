import { composeTest } from "../compose"
import { openLocationLifecycleApp } from "./app"
import { locationLifecycleSimpleSlice } from "./simple"

export default composeTest({
  id: "location-lifecycle-simple",
  description: "Simple model of LocationServiceMap caching, retain scopes, invalidation, and interaction settlement",
  slice: locationLifecycleSimpleSlice,
  open: () => openLocationLifecycleApp(),
  close: (app) => app.close(),
  restartWeight: 1,
})

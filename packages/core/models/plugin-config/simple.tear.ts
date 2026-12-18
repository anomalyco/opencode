import { composeTest } from "../compose"
import { openPluginConfigApp } from "./app"
import { pluginConfigSimpleSlice } from "./simple"

export default composeTest({
  id: "plugin-config-simple",
  description: "Simple Plugin & Config Registry model composed over EventBus",
  slice: pluginConfigSimpleSlice,
  open: () => openPluginConfigApp(),
  close: (app) => app.close(),
  restartWeight: 2,
})

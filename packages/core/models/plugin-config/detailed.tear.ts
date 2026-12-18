import { composeTest } from "../compose"
import { openPluginConfigApp } from "./app"
import { pluginConfigDetailedSlice } from "./detailed"

export default composeTest({
  id: "plugin-config-detailed",
  description:
    "Detailed Plugin & Config Registry model (State, PluginHooks, Plugin, Config, Flag) with concurrency and restarts",
  slice: pluginConfigDetailedSlice,
  open: () => openPluginConfigApp(),
  close: (app) => app.close(),
  concurrency: 2,
  restartWeight: 2,
})

import { Schema } from "effect"
import { Rpc, RpcGroup } from "effect/rpc"

const ServerReadyData = Schema.Struct({
  url: Schema.String,
})

export const AppAwaitInitialization = Rpc.make("AppAwaitInitialization", { success: ServerReadyData })

export const AppReconnectService = Rpc.make("AppReconnectService", { success: ServerReadyData })

// The waiting deep links, if this renderer is the first to take them. Renderers take once on startup and again on each
// DeepLinkReceived.
export const AppTakeDeepLinks = Rpc.make("AppTakeDeepLinks", { success: Schema.Array(Schema.String) })

export const AppIsFirstLaunchOnboardingPending = Rpc.make("AppIsFirstLaunchOnboardingPending", {
  success: Schema.Boolean,
})

export const AppFinishFirstLaunchOnboarding = Rpc.make("AppFinishFirstLaunchOnboarding", {
  payload: { createDefaultProject: Schema.Boolean },
  success: Schema.NullOr(Schema.String),
})

export const AppCheckAppExists = Rpc.make("AppCheckAppExists", {
  payload: { appName: Schema.String },
  success: Schema.Boolean,
})

export const AppResolveAppPath = Rpc.make("AppResolveAppPath", {
  payload: { appName: Schema.String },
  success: Schema.NullOr(Schema.String),
})

export const AppSetBackgroundColor = Rpc.make("AppSetBackgroundColor", {
  payload: { color: Schema.String },
})

export const AppExportDebugLogs = Rpc.make("AppExportDebugLogs", { success: Schema.String })

export const AppSetForceFocus = Rpc.make("AppSetForceFocus", {
  payload: { enabled: Schema.Boolean },
})

export const AppRecordFatalRendererError = Rpc.make("AppRecordFatalRendererError", {
  payload: {
    error: Schema.Struct({
      error: Schema.String,
      url: Schema.String,
      version: Schema.optionalKey(Schema.String),
      platform: Schema.String,
      os: Schema.optionalKey(Schema.String),
    }),
  },
})

export const AppGetSpellcheckEnabled = Rpc.make("AppGetSpellcheckEnabled", { success: Schema.Boolean })

export const AppSetSpellcheckEnabled = Rpc.make("AppSetSpellcheckEnabled", {
  payload: { enabled: Schema.Boolean },
})

export const AppGetSmoothScrollingEnabled = Rpc.make("AppGetSmoothScrollingEnabled", { success: Schema.Boolean })

export const AppSetSmoothScrollingEnabled = Rpc.make("AppSetSmoothScrollingEnabled", {
  payload: { enabled: Schema.Boolean },
})

export const AppGetKeepServiceRunning = Rpc.make("AppGetKeepServiceRunning", { success: Schema.Boolean })

export const AppSetKeepServiceRunning = Rpc.make("AppSetKeepServiceRunning", {
  payload: { enabled: Schema.Boolean },
})

export const AppSetNativeTranslations = Rpc.make("AppSetNativeTranslations", {
  payload: { value: Schema.Unknown },
})

// The installed font families, for the appearance font pickers. Enumerated in the main process so every
// platform lists the system's fonts without a renderer permission prompt.
export const AppListFonts = Rpc.make("AppListFonts", { success: Schema.Array(Schema.String) })

export const AppRelaunch = Rpc.make("AppRelaunch")

export const AppRpcs = RpcGroup.make(
  AppAwaitInitialization,
  AppReconnectService,
  AppTakeDeepLinks,
  AppIsFirstLaunchOnboardingPending,
  AppFinishFirstLaunchOnboarding,
  AppCheckAppExists,
  AppResolveAppPath,
  AppSetBackgroundColor,
  AppExportDebugLogs,
  AppSetForceFocus,
  AppGetSpellcheckEnabled,
  AppSetSpellcheckEnabled,
  AppGetSmoothScrollingEnabled,
  AppSetSmoothScrollingEnabled,
  AppGetKeepServiceRunning,
  AppSetKeepServiceRunning,
  AppRecordFatalRendererError,
  AppSetNativeTranslations,
  AppListFonts,
  AppRelaunch,
)

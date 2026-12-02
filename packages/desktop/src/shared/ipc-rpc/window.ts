import { desktopZoomLevels } from "@opencode/app/desktop-menu"
import { Schema } from "effect"
import { Rpc, RpcGroup } from "effect/rpc"

export const WindowThemeReady = Rpc.make("WindowThemeReady")

export const WindowRequestMicrophone = Rpc.make("WindowRequestMicrophone", { success: Schema.Boolean })

export const WindowSetVoiceCallActive = Rpc.make("WindowSetVoiceCallActive", { payload: { active: Schema.Boolean } })

export const WindowGetFocused = Rpc.make("WindowGetFocused", { success: Schema.Boolean })

export const WindowGetFullscreen = Rpc.make("WindowGetFullscreen", { success: Schema.Boolean })

export const WindowSetFocus = Rpc.make("WindowSetFocus")

export const WindowShow = Rpc.make("WindowShow")

export const WindowGetZoomFactor = Rpc.make("WindowGetZoomFactor", { success: Schema.Number })

export const WindowSetZoomFactor = Rpc.make("WindowSetZoomFactor", {
  payload: { factor: Schema.Number },
})

export const WindowGetZoomLevel = Rpc.make("WindowGetZoomLevel", { success: Schema.Literals(desktopZoomLevels) })

export const WindowSetZoomLevel = Rpc.make("WindowSetZoomLevel", {
  payload: { level: Schema.Literals(desktopZoomLevels) },
})

export const WindowGetPinchZoomEnabled = Rpc.make("WindowGetPinchZoomEnabled", {
  success: Schema.Boolean,
})

export const WindowSetPinchZoomEnabled = Rpc.make("WindowSetPinchZoomEnabled", {
  payload: { enabled: Schema.Boolean },
})

export const WindowSetTitlebar = Rpc.make("WindowSetTitlebar", {
  payload: {
    theme: Schema.Struct({
      mode: Schema.Literals(["light", "dark"]),
      scheme: Schema.optionalKey(Schema.Literals(["system", "light", "dark"])),
    }),
  },
})

export const WindowSetTrafficLightsPosition = Rpc.make("WindowSetTrafficLightsPosition", {
  payload: { x: Schema.Number, y: Schema.Number },
})

export const WindowSetTaskbarBadge = Rpc.make("WindowSetTaskbarBadge", {
  payload: { count: Schema.Int, description: Schema.String },
})

export const WindowRequestAttention = Rpc.make("WindowRequestAttention")

export const WindowSetTaskbarProgress = Rpc.make("WindowSetTaskbarProgress", {
  payload: { mode: Schema.Literals(["none", "indeterminate", "paused", "error"]) },
})

export const WindowShowToast = Rpc.make("WindowShowToast", {
  payload: { tag: Schema.String, title: Schema.String, body: Schema.String },
})

export const WindowDismissToast = Rpc.make("WindowDismissToast", { payload: { tag: Schema.String } })

/** Opens a torn-off tab's route in a new window at the screen point it was dropped on. */
export const WindowTearOffTab = Rpc.make("WindowTearOffTab", {
  payload: { url: Schema.String, x: Schema.Number, y: Schema.Number },
  success: Schema.Boolean,
})

/** Builds a torn-off tab's window while the tab is still dragged, so the drop shows it at once. */
export const WindowPrepareTearOffTab = Rpc.make("WindowPrepareTearOffTab", {
  payload: { url: Schema.String },
  success: Schema.Boolean,
})

/** Drops the prepared window when the drag ends back inside the strip. */
export const WindowCancelTearOffTab = Rpc.make("WindowCancelTearOffTab")

export const WindowRpcs = RpcGroup.make(
  WindowRequestAttention,
  WindowRequestMicrophone,
  WindowSetVoiceCallActive,
  WindowThemeReady,
  WindowGetFocused,
  WindowGetFullscreen,
  WindowSetFocus,
  WindowShow,
  WindowGetZoomFactor,
  WindowSetZoomFactor,
  WindowGetZoomLevel,
  WindowSetZoomLevel,
  WindowGetPinchZoomEnabled,
  WindowSetPinchZoomEnabled,
  WindowSetTitlebar,
  WindowSetTrafficLightsPosition,
  WindowSetTaskbarBadge,
  WindowSetTaskbarProgress,
  WindowShowToast,
  WindowDismissToast,
  WindowTearOffTab,
  WindowPrepareTearOffTab,
  WindowCancelTearOffTab,
)

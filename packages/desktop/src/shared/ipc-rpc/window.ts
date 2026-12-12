import { desktopCloseChoices } from "@opencode/app/desktop-close"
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

export const WindowOpenSettings = Rpc.make("WindowOpenSettings", {
  payload: { url: Schema.String },
  success: Schema.Boolean,
})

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

export const WindowGetCloseAction = Rpc.make("WindowGetCloseAction", {
  success: Schema.Literals(desktopCloseChoices),
})

export const WindowSetCloseAction = Rpc.make("WindowSetCloseAction", {
  payload: { choice: Schema.Literals(desktopCloseChoices) },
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

export const WindowRpcs = RpcGroup.make(
  WindowRequestAttention,
  WindowRequestMicrophone,
  WindowSetVoiceCallActive,
  WindowThemeReady,
  WindowGetFocused,
  WindowGetFullscreen,
  WindowSetFocus,
  WindowShow,
  WindowOpenSettings,
  WindowGetZoomFactor,
  WindowSetZoomFactor,
  WindowGetZoomLevel,
  WindowSetZoomLevel,
  WindowGetPinchZoomEnabled,
  WindowSetPinchZoomEnabled,
  WindowGetCloseAction,
  WindowSetCloseAction,
  WindowSetTitlebar,
  WindowSetTrafficLightsPosition,
  WindowSetTaskbarBadge,
  WindowSetTaskbarProgress,
  WindowShowToast,
  WindowDismissToast,
)

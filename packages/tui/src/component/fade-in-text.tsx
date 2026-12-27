import { RGBA, type OptimizedBuffer, type RenderContext, type TextOptions } from "@opentui/core"
import { extend, type JSX } from "@opentui/solid"
import { splitProps } from "solid-js"
import { useConfig } from "../config"
import { MaskedTextRenderable } from "./masked-text"
import { clamp, coast, smootherstep } from "./tab-pulse"

type FadeInTextOptions = TextOptions & {
  backdrop?: RGBA
  enabled?: boolean
  sweepOffset?: number
  sweepWidth?: number
}

const DURATION = 200
const FEATHER = 8

class FadeInTextRenderable extends MaskedTextRenderable {
  private _backdrop = RGBA.defaultBackground()
  private _enabled = true
  private _sweepOffset = 0
  private _sweepWidth: number | undefined
  private elapsed = 0
  private shadeEnd = -1
  private shadeFront = 0
  private readonly shadeColumn = (end: number, column: number) => {
    if (end !== this.shadeEnd) {
      this.shadeEnd = end
      const progress = this.elapsed / DURATION
      this.shadeFront = -FEATHER + coast(progress) * ((this._sweepWidth ?? end) + FEATHER * 2)
    }
    return 1 - smootherstep(clamp((this.shadeFront - (this._sweepOffset + column)) / FEATHER))
  }

  constructor(ctx: RenderContext, options: FadeInTextOptions) {
    super(ctx, options)
    this.matrix[15] = 1
    this.updateBackdrop()
    if (options.backdrop) this.backdrop = options.backdrop
    if (options.enabled === false) this.enabled = false
    this.restart()
  }

  // The app's frame rate, on the shared clock, only while the sweep runs and the text is drawn.
  private restart() {
    this.animationFps = this._enabled && this.elapsed < DURATION ? 60 : undefined
  }

  set backdrop(value: RGBA) {
    if (value.equals(this._backdrop)) return
    this._backdrop = value
    this.updateBackdrop()
    this.requestRender()
  }

  set enabled(value: boolean) {
    if (value === this._enabled) return
    this._enabled = value
    this.restart()
    this.requestRender()
  }

  set sweepOffset(value: number | undefined) {
    this._sweepOffset = value ?? 0
    this.requestRender()
  }

  set sweepWidth(value: number | undefined) {
    this._sweepWidth = value
    this.requestRender()
  }

  private updateBackdrop() {
    this.matrix[3] = this._backdrop.r
    this.matrix[7] = this._backdrop.g
    this.matrix[11] = this._backdrop.b
  }

  protected override onAnimationTick(deltaTime: number) {
    this.elapsed = Math.min(DURATION, this.elapsed + deltaTime)
    this.restart()
    this.requestRender()
  }

  protected override renderSelf(buffer: OptimizedBuffer) {
    if (!this._enabled || this.elapsed >= DURATION) return super.renderSelf(buffer)
    if (!this.visible || this.isDestroyed || !Number.isFinite(this.width) || this.width <= 0 || this.height <= 0) return
    this.shadeEnd = -1
    this.renderMasked(buffer, 1, this.shadeColumn)
  }
}

extend({ fade_in_text: FadeInTextRenderable })

declare module "@opentui/solid" {
  interface OpenTUIComponents {
    fade_in_text: typeof FadeInTextRenderable
  }
}

type Props = Omit<JSX.IntrinsicElements["text"], "ref"> & {
  animate?: boolean
  backdrop?: RGBA
  sweepOffset?: number
  sweepWidth?: number
}

export function FadeInText(props: Props) {
  const config = useConfig().data
  const [local, text] = splitProps(props, ["animate", "backdrop", "sweepOffset", "sweepWidth"])
  return (
    <fade_in_text
      {...text}
      backdrop={local.backdrop}
      enabled={(local.animate ?? true) && (config.animations ?? true)}
      sweepOffset={local.sweepOffset}
      sweepWidth={local.sweepWidth}
    />
  )
}

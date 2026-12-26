import { RGBA, type OptimizedBuffer, type RenderContext, type TextOptions } from "@opentui/core"
import { extend, type JSX } from "@opentui/solid"
import { splitProps } from "solid-js"
import { MaskedTextRenderable } from "./masked-text"
import { coast, intensityAt } from "./tab-pulse"

type ShimmerTextOptions = TextOptions & {
  shimmer: RGBA
}

const DURATION = 1200

class ShimmerTextRenderable extends MaskedTextRenderable {
  private _shimmer = RGBA.defaultForeground()
  private elapsed = 0
  private shadeEnd = -1
  private shadeFront = 0
  private readonly shadeColumn = (end: number, column: number) => {
    if (end !== this.shadeEnd) {
      this.shadeEnd = end
      this.shadeFront = -4 + coast(this.elapsed / DURATION) * (end + 22)
    }
    return intensityAt(column, this.shadeFront, 4, 18)
  }

  constructor(ctx: RenderContext, options: ShimmerTextOptions) {
    super(ctx, options)
    this.matrix[3] = this._shimmer.r
    this.matrix[7] = this._shimmer.g
    this.matrix[11] = this._shimmer.b
    this.matrix[15] = 1
    if (options.shimmer) this.shimmer = options.shimmer
    // The app's frame rate; ticks on the shared clock only while drawn.
    this.animationFps = 60
  }

  set shimmer(value: RGBA) {
    if (value.equals(this._shimmer)) return
    this._shimmer = value
    this.matrix[3] = value.r
    this.matrix[7] = value.g
    this.matrix[11] = value.b
    this.requestRender()
  }

  protected override onAnimationTick(deltaTime: number) {
    this.elapsed = (this.elapsed + deltaTime) % DURATION
    this.requestRender()
  }

  protected override renderSelf(buffer: OptimizedBuffer) {
    if (!this.visible || this.isDestroyed || !Number.isFinite(this.width) || this.width <= 0 || this.height <= 0) return
    this.shadeEnd = -1
    this.renderMasked(buffer, 0, this.shadeColumn)
  }
}

extend({ shimmer_text: ShimmerTextRenderable })

declare module "@opentui/solid" {
  interface OpenTUIComponents {
    shimmer_text: typeof ShimmerTextRenderable
  }
}

type Props = Omit<JSX.IntrinsicElements["text"], "ref"> & { shimmer: RGBA }

export function ShimmerText(props: Props) {
  const [local, text] = splitProps(props, ["shimmer"])
  return <shimmer_text {...text} shimmer={local.shimmer} />
}

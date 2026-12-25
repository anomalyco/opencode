import {
  BoxRenderable,
  OptimizedBuffer,
  RGBA,
  TargetChannel,
  TextRenderable,
  type BufferAccess,
  type RenderContext,
  type TextOptions,
} from "@opentui/core"
import { extend } from "@opentui/solid"
import { coast, intensityAt, smootherstep } from "./tab-pulse"

type TitleShimmerOptions = TextOptions & {
  rename?: { title: string; pending: boolean }
  enabled?: boolean
  backdrop?: RGBA
}

const SHIMMER_DURATION = 1200
const SHIMMER_FADE = 240
const ARRIVAL_DURATION = 450
const WIPE_FEATHER = 4
const TRANSPARENT = RGBA.fromValues(0, 0, 0, 0)
// Native text draws wide glyphs as a head followed by flagged continuation cells.
const CONTINUATION = 0xc0000000 | 0

export class TitleShimmerRenderable extends TextRenderable {
  private _rename: TitleShimmerOptions["rename"]
  private _enabled: boolean
  private _backdrop: RGBA
  private pendingTitle: string | undefined
  private elapsed = 0
  private blend = 0
  private arrival: number | undefined
  private scratch: OptimizedBuffer | undefined
  private previous: OptimizedBuffer | undefined
  private mask = new Float32Array(0)
  private matrix = new Float32Array(16)
  private targetBuffer: OptimizedBuffer | undefined
  private wipeCut = 0
  private readonly clip = { left: 0, top: 0, right: 0, bottom: 0 }
  private readonly wipePrevious = (cells: BufferAccess) => {
    const scratch = this.scratch!
    const previous = this.previous!
    const clip = this.clip
    const cut = this.wipeCut
    // Snapshot slices must also end on whole glyphs; framebuffer clipping alone can split them.
    for (let row = 0; row < Math.min(this.height, previous.height); row++) {
      let left = Math.max(cut, clip.left)
      let right = Math.min(previous.width, clip.right)
      const offset = row * previous.width
      while (left < right && (cells.char[offset + left] & CONTINUATION) === CONTINUATION) left++
      while (right > left && right < previous.width && (cells.char[offset + right] & CONTINUATION) === CONTINUATION)
        right--
      if (right > left) scratch.drawFrameBuffer(left, row, previous, left, row, right - left, 1)
    }
  }
  private readonly shadeCells = (cells: BufferAccess) => {
    const scratch = this.scratch!
    const buffer = this.targetBuffer!
    const characters = cells.char
    let end = 0
    for (let row = 0; row < this.height; row++) {
      let column = this.width
      while (
        column > 0 &&
        (characters[row * this.width + column - 1] === 32 || characters[row * this.width + column - 1] === 0)
      )
        column--
      end = Math.max(end, column)
    }
    const wipeFront =
      this.arrival !== undefined && this.previous
        ? -WIPE_FEATHER +
          coast(this.arrival / ARRIVAL_DURATION) * (Math.max(end, this.previous.width) + WIPE_FEATHER * 2)
        : undefined
    const cut = Math.max(0, Math.min(this.width, Math.round(wipeFront ?? 0)))
    if (wipeFront !== undefined && this.previous) {
      scratch.clear(TRANSPARENT)
      scratch.pushScissorRect(0, 0, cut, this.height)
      this.drawToBuffer(scratch, 0, 0)
      scratch.popScissorRect()
      this.wipeCut = cut
      this.previous.withBuffers(this.wipePrevious)
    }
    scratch.clearScissorRects()
    if (this.mask.length !== this.width * this.height * 3) this.mask = new Float32Array(this.width * this.height * 3)
    if (wipeFront === undefined) {
      if (!this.previous)
        this.previous = OptimizedBuffer.create(Math.max(1, end), this.height, this._ctx.widthMethod, {
          owner: this._ctx.nativeScene,
          respectAlpha: true,
        })
      if (this.previous.width !== Math.max(1, end) || this.previous.height !== this.height)
        this.previous.resize(Math.max(1, end), this.height)
      this.previous.clear(TRANSPARENT)
      this.previous.drawFrameBuffer(0, 0, scratch)
    }
    const front = -4 + coast(this.elapsed / SHIMMER_DURATION) * ((this.previous?.width ?? end) + 4 + 18)
    const level = smootherstep(this.blend)
    let strength = 0
    for (let cell = 0; cell < characters.length; cell++) {
      const column = cell % this.width
      if ((characters[cell] & CONTINUATION) !== CONTINUATION) {
        const old = wipeFront === undefined || column >= cut
        let visibility = old ? 1 - 0.6 * level * (1 - intensityAt(column, front, 4, 18)) : 1
        if (wipeFront !== undefined) {
          let width = 1
          while (column + width < this.width && (characters[cell + width] & CONTINUATION) === CONTINUATION) width++
          const distance = old ? column - wipeFront : wipeFront - (column + width)
          visibility *= smootherstep(Math.max(0, Math.min(1, distance / WIPE_FEATHER)))
        }
        strength = 1 - visibility
      }
      this.mask[cell * 3] = column
      this.mask[cell * 3 + 1] = Math.floor(cell / this.width)
      this.mask[cell * 3 + 2] = strength
    }
    scratch.colorMatrix(this.matrix, this.mask, 1, TargetChannel.FG)
    buffer.drawFrameBuffer(this.screenX, this.screenY, scratch)
  }

  constructor(ctx: RenderContext, options: TitleShimmerOptions) {
    super(ctx, options)
    this._rename = options.rename
    this.pendingTitle = options.rename?.title
    this._enabled = options.enabled ?? true
    this._backdrop = options.backdrop ?? RGBA.defaultBackground()
    this.matrix[15] = 1
    this.updateBackdrop()
    this.changed()
  }

  private get animating() {
    return this._enabled && (this.shimmering || this.arrival !== undefined || this.blend > 0)
  }

  private get shimmering() {
    return this._rename?.pending && this._rename.title === this.pendingTitle
  }

  set rename(value: TitleShimmerOptions["rename"]) {
    if (value?.title === this._rename?.title && value?.pending === this._rename?.pending) return
    if (value?.pending && !this._rename?.pending) {
      if (this.pendingTitle !== value.title) this.blend = 0
      this.pendingTitle = value.title
      if (this.blend === 0) this.elapsed = 0
      this.arrival = undefined
      this.previous?.destroy()
      this.previous = undefined
    }
    // Only an automatic rename replaces the last painted title with a wipe.
    if (value?.title !== this._rename?.title) {
      this.arrival = value && this._rename?.pending && this._enabled && this.previous ? 0 : undefined
      if (this.arrival === undefined) this.blend = 0
    }
    this._rename = value
    this.changed()
  }

  set enabled(value: boolean) {
    if (value === this._enabled) return
    this._enabled = value
    if (!value) {
      this.arrival = undefined
      this.blend = 0
    }
    this.changed()
  }

  set backdrop(value: RGBA) {
    if (value.equals(this._backdrop)) return
    this._backdrop = value
    this.updateBackdrop()
    this.requestRender()
  }

  private updateBackdrop() {
    this.matrix[3] = this._backdrop.r
    this.matrix[7] = this._backdrop.g
    this.matrix[11] = this._backdrop.b
  }

  // The app's frame rate, on the shared clock, only while animating and drawn. The clock's first tick measures
  // from the subscription, so a fade never inherits time spent idle before it started.
  private changed() {
    this.animationFps = this.animating ? 60 : undefined
    if (!this.animating) {
      this.previous?.destroy()
      this.previous = undefined
    }
    this.requestRender()
  }

  protected override onAnimationTick(delta: number) {
    this.elapsed = (this.elapsed + delta) % SHIMMER_DURATION
    if (this.arrival !== undefined) {
      this.arrival += delta
      if (this.arrival >= ARRIVAL_DURATION) {
        this.arrival = undefined
        this.blend = 0
      }
    }
    this.blend = Math.max(
      0,
      Math.min(1, this.blend + (this.shimmering || this.arrival !== undefined ? delta : -delta) / SHIMMER_FADE),
    )
    this.changed()
  }

  protected override renderSelf(buffer: OptimizedBuffer) {
    if (!this.visible || this.isDestroyed || !Number.isFinite(this.width) || this.width <= 0 || this.height <= 0) return
    if (!this.animating) return super.renderSelf(buffer)
    if (!this.scratch)
      this.scratch = OptimizedBuffer.create(this.width, this.height, this._ctx.widthMethod, {
        owner: this._ctx.nativeScene,
        respectAlpha: true,
      })
    if (this.scratch.width !== this.width || this.scratch.height !== this.height)
      this.scratch.resize(this.width, this.height)

    // Shade locally, then composite: colorMatrix itself does not respect ancestor scissors.
    this.scratch.clear(TRANSPARENT)
    // OpenTUI's framebuffer compositor can paint a cut wide glyph. Clip the native text draw first.
    const clip = this.clip
    clip.left = Math.max(0, -this.screenX)
    clip.top = Math.max(0, -this.screenY)
    clip.right = Math.min(this.width, buffer.width - this.screenX)
    clip.bottom = Math.min(this.height, buffer.height - this.screenY)
    for (let parent = this.parent; parent; parent = parent.parent) {
      if (parent.overflow === "visible" || parent.width <= 0 || parent.height <= 0) continue
      const border = parent instanceof BoxRenderable ? parent.border : false
      const left = Number(border === true || (Array.isArray(border) && border.includes("left")))
      const top = Number(border === true || (Array.isArray(border) && border.includes("top")))
      clip.left = Math.max(clip.left, parent.screenX - this.screenX + left)
      clip.top = Math.max(clip.top, parent.screenY - this.screenY + top)
      clip.right = Math.min(
        clip.right,
        parent.screenX -
          this.screenX +
          parent.width -
          Number(border === true || (Array.isArray(border) && border.includes("right"))),
      )
      clip.bottom = Math.min(
        clip.bottom,
        parent.screenY -
          this.screenY +
          parent.height -
          Number(border === true || (Array.isArray(border) && border.includes("bottom"))),
      )
    }
    this.scratch.pushScissorRect(
      clip.left,
      clip.top,
      Math.max(0, clip.right - clip.left),
      Math.max(0, clip.bottom - clip.top),
    )
    this.drawToBuffer(this.scratch, 0, 0)
    this.targetBuffer = buffer
    this.scratch.withBuffers(this.shadeCells)
    this.targetBuffer = undefined
  }

  protected override destroySelf() {
    this.previous?.destroy()
    this.previous = undefined
    this.scratch?.destroy()
    this.scratch = undefined
    super.destroySelf()
  }
}

extend({ title_shimmer: TitleShimmerRenderable })

declare module "@opentui/solid" {
  interface OpenTUIComponents {
    title_shimmer: typeof TitleShimmerRenderable
  }
}

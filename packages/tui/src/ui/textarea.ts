import { RGBA, TextareaRenderable, type OptimizedBuffer } from "@opentui/core"
import { extend } from "@opentui/solid"

const transparent = RGBA.fromValues(0, 0, 0, 0)

/**
 * OpenTUI repaints a textarea's viewport background with a hard-coded white foreground.
 * Terminal IMEs (Windows Terminal in particular) draw the preedit/composition text with
 * the attributes of the cell at the cursor, so that white makes the composition string
 * invisible on light themes. Paint the background and foreground ourselves and stop
 * OpenTUI from repainting the viewport.
 *
 * See https://github.com/anomalyco/opencode/issues/60469
 */
class ImeSafeTextarea extends TextareaRenderable {
  protected override renderSelf(buffer: OptimizedBuffer) {
    // The native renderer runs the paint commands recorded here in a second pass, so this
    // default must stay cleared for the frame rather than being restored around the call.
    this.editBuffer.setDefaultBg(null)
    const x = Math.trunc(this.screenX)
    const y = Math.trunc(this.screenY)
    const background = this.backgroundColor
    const blank = " ".repeat(this.width)
    if (background.a > 0) buffer.fillRect(x, y, this.width, this.height, background)
    for (let row = 0; row < this.height; row++) {
      buffer.drawText(blank, x, y + row, this.textColor, transparent)
    }
    super.renderSelf(buffer)
  }
}

extend({ textarea: ImeSafeTextarea })

import { ActivationConstraint } from "@dnd-kit/abstract"

const TOUCH_HOLD_MS = 250

const TOUCH_MOVE_PX = 5

export class TouchTabDrag extends ActivationConstraint<PointerEvent> {
  private origin: { pointerID: number; x: number; y: number; time: number } | undefined

  constructor() {
    super({})
  }

  onEvent(event: PointerEvent) {
    if (event.type === "pointerdown") {
      this.origin = { pointerID: event.pointerId, x: event.clientX, y: event.clientY, time: performance.now() }

      return
    }

    const origin = this.origin

    if (event.type !== "pointermove" || !origin || event.pointerId !== origin.pointerID) return

    if (Math.hypot(event.clientX - origin.x, event.clientY - origin.y) <= TOUCH_MOVE_PX) return

    this.abort()

    if (performance.now() - origin.time >= TOUCH_HOLD_MS) this.activate(event)
  }

  abort() {
    this.origin = undefined
  }
}

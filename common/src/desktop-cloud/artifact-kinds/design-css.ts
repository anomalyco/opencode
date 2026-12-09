import {
  DESIGN_FONT_STACKS,
  FONT_STACKS,
  type CornerRadii,
  type DesignFontId,
  type FrameShadow,
  type Gradient,
  type Radius,
  type Shadow,
} from './design'

/**
 * The CSS for a design's style fields, shared by the renderer, the editor's panels and code
 * export so a shadow, gradient, corner or font looks the same everywhere. Pure: no React, no DOM.
 * `color` resolves a design colour (token name, hex or "transparent") to a CSS colour; an empty
 * result (an unknown token) draws as transparent rather than printing "undefined".
 */
export type ColorResolver = (color: string) => string | undefined

/** The box-shadow of each preset ('none' draws nothing). */
export const SHADOW_PRESET_CSS: Record<Exclude<Shadow, 'none'>, string> = {
  sm: '0 1px 2px rgba(15, 23, 42, 0.06), 0 1px 3px rgba(15, 23, 42, 0.08)',
  md: '0 4px 12px rgba(15, 23, 42, 0.08), 0 2px 4px rgba(15, 23, 42, 0.06)',
  lg: '0 24px 48px -12px rgba(15, 23, 42, 0.18), 0 8px 16px -8px rgba(15, 23, 42, 0.12)',
  xl: '0 40px 80px -20px rgba(15, 23, 42, 0.28), 0 16px 32px -16px rgba(15, 23, 42, 0.18)',
  inner: 'inset 0 2px 6px rgba(15, 23, 42, 0.12)',
}

const length = (value: number) => (value === 0 ? '0' : `${value}px`)
const resolve = (value: string, color: ColorResolver) => color(value) || 'transparent'
const percent = (share: number) => `${Math.round(share * 10_000) / 100}%`

/**
 * A frame's box-shadow: a preset's value, or the custom layers in order (the first on top).
 * undefined for no shadow, 'none' or an empty list.
 */
export function shadowCss(shadow: FrameShadow | undefined, color: ColorResolver): string | undefined {
  if (shadow === undefined || shadow === 'none') return undefined
  if (typeof shadow === 'string') return SHADOW_PRESET_CSS[shadow]
  if (shadow.length === 0) return undefined
  return shadow
    .map((layer) => {
      const parts = [length(layer.x), length(layer.y), length(layer.blur)]
      if (layer.spread !== undefined) parts.push(length(layer.spread))
      return `${layer.inset ? 'inset ' : ''}${parts.join(' ')} ${resolve(layer.color, color)}`
    })
    .join(', ')
}

/**
 * A gradient's background-image. `stops` (2+, sorted by `at`) win over from/to; a radial
 * gradient spreads from `center` (default the middle), a linear one runs at `angle` (default 180).
 */
export function gradientCss(gradient: Gradient, color: ColorResolver): string {
  const colors =
    gradient.stops && gradient.stops.length >= 2
      ? [...gradient.stops].sort((a, b) => a.at - b.at).map((stop) => `${resolve(stop.color, color)} ${percent(stop.at)}`)
      : [resolve(gradient.from, color), resolve(gradient.to, color)]
  if (gradient.kind === 'radial') {
    const at = gradient.center ? `${percent(gradient.center[0])} ${percent(gradient.center[1])}` : 'center'
    return `radial-gradient(circle at ${at}, ${colors.join(', ')})`
  }
  return `linear-gradient(${gradient.angle ?? 180}deg, ${colors.join(', ')})`
}

/**
 * A border-radius: "12px" for a number, "a b c d" px (top-left, top-right, bottom-right,
 * bottom-left) for a tuple. Callers drawing a non-rect shape ignore a tuple themselves.
 */
export function radiusCss(radius: Radius | undefined): string | undefined {
  if (radius === undefined) return undefined
  if (typeof radius === 'number') return `${radius}px`
  return radius.map((corner) => `${corner}px`).join(' ')
}

/** The four corners of a radius ([tl, tr, br, bl]), for code that needs numbers. */
export function cornerRadii(radius: Radius | undefined): CornerRadii | undefined {
  if (radius === undefined) return undefined
  return typeof radius === 'number' ? [radius, radius, radius, radius] : radius
}

/** The CSS font-family stack of a design font id (an unknown id gets the system sans). */
export function fontStack(id: DesignFontId | undefined): string {
  return (id !== undefined && Object.hasOwn(DESIGN_FONT_STACKS, id) ? DESIGN_FONT_STACKS[id] : FONT_STACKS.system).stack
}

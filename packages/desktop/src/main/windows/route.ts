/**
 * Whether a string is one of the app's own routes, the only kind of initial URL a window may carry. A torn-off tab
 * hands the renderer a route it navigates its memory router to, never a URL the window loads.
 */
export function isAppRoute(value: string) {
  if (!value.startsWith("/") || value.startsWith("//")) return false

  if (value.includes("\\")) return false

  if (/[\u0000-\u001f\u007f]/.test(value)) return false

  return value.length <= 2048
}

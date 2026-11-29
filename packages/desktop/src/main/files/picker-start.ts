import path from "node:path"

/**
 * Where a native picker may open, best first: `check` must exist for `use` to be passed as its default path. Without
 * one, Windows opens at the Desktop, and shows "Location is not available" before the picker when that folder is
 * missing or redirected away; a folder that exists always opens cleanly. A save picker keeps the suggested file name
 * in whichever folder it opens. A relative request names no folder; a save picker still suggests its file name at home.
 */
export function pickerStarts(requested: string | undefined, home: string, save: boolean) {
  const trimmed = requested?.trim()
  const absolute = trimmed && path.isAbsolute(trimmed) ? trimmed : undefined
  const filename = save && trimmed ? path.basename(trimmed) : undefined

  return [
    ...(absolute ? [{ check: save ? path.dirname(absolute) : absolute, use: absolute }] : []),
    { check: home, use: filename ? path.join(home, filename) : home },
  ]
}

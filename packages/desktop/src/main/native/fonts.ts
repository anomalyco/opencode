import { execFile } from "node:child_process"
import { promisify } from "node:util"
import { Effect, Option, Result, Schema } from "effect"

const execFileAsync = promisify(execFile)

const fontFamiliesSchema = Schema.Array(Schema.String)

// Installed fonts change rarely; enumerate once per process.
let cached: Promise<string[]> | undefined

/** The sorted, de-duplicated family names of the fonts installed on this system. */
export const listSystemFonts = Effect.fn("DesktopFonts.list")(function* () {
  return yield* Effect.promise(() => (cached ??= enumerate()))
})

function enumerate(): Promise<string[]> {
  if (process.platform === "darwin") return macosFamilies()

  if (process.platform === "win32") return windowsFamilies()

  return linuxFamilies()
}

// NSFontManager answers the same family list the standard macOS font panel shows, without reading font files.
async function macosFamilies(): Promise<string[]> {
  const script = String.raw`ObjC.import("AppKit");
const families = $.NSFontManager.sharedFontManager.availableFontFamilies;
const names = [];
for (let i = 0; i < families.count; i++) names.push(ObjC.unwrap(families.objectAtIndex(i)));
JSON.stringify(names)`

  const result = await execFileAsync("osascript", ["-l", "JavaScript", "-e", script]).catch(() => undefined)

  return result ? parseFontFamilyJson(result.stdout) : []
}

// InstalledFontCollection gives clean family names, unlike the registry, which lists every face and style.
async function windowsFamilies(): Promise<string[]> {
  const script =
    "Add-Type -AssemblyName System.Drawing; [System.Drawing.Text.InstalledFontCollection]::new().Families | % { $_.Name }"

  const result = await execFileAsync("powershell.exe", ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", script], {
    windowsHide: true,
  }).catch(() => undefined)

  return result ? parseNameList(result.stdout) : []
}

async function linuxFamilies(): Promise<string[]> {
  const result = await execFileAsync("fc-list", [":", "family"]).catch(() => undefined)

  return result ? parseFcList(result.stdout) : []
}

/** Parses `fc-list : family` output: one line per face, comma-separated family aliases. */
export function parseFcList(output: string): string[] {
  return uniqueSorted(
    output
      .split(/\r?\n/)
      .flatMap((line) => line.split(","))
      .map((name) => name.trim())
      .filter((name) => name.length > 0),
  )
}

/** Parses one family name per line, as PowerShell's `InstalledFontCollection` prints. */
export function parseNameList(output: string): string[] {
  return uniqueSorted(
    output
      .split(/\r?\n/)
      .map((name) => name.trim())
      .filter((name) => name.length > 0),
  )
}

/** Parses a JSON array of family names, as the macOS osascript script prints. */
export function parseFontFamilyJson(output: string): string[] {
  const parsed = Result.getOrElse(Result.try(() => JSON.parse(output.trim() || "[]")), () => undefined)

  return uniqueSorted(Option.getOrElse(Schema.decodeUnknownOption(fontFamiliesSchema)(parsed), () => []))
}

function uniqueSorted(names: readonly string[]): string[] {
  return [...new Set(names)].sort((a, b) => a.localeCompare(b))
}

import { execFile } from "node:child_process"
import path from "node:path"

type Environment = Readonly<Record<string, string | undefined>>

/**
 * Whether interface animations should hold still: `OPENCODE_REDUCE_MOTION` when it is set, otherwise the operating
 * system's reduced-motion setting. A system that cannot be asked counts as no preference.
 */
export async function reducedMotion(environment: Environment = process.env, platform = process.platform) {
  const override = environment.OPENCODE_REDUCE_MOTION?.toLowerCase()
  if (override) return override !== "0" && override !== "false"
  const [command, args] = query(environment, platform)
  const output = await new Promise<string>((resolve) =>
    execFile(command, args, { encoding: "utf8", timeout: 500, windowsHide: true }, (error, stdout) =>
      resolve(error ? "" : stdout),
    ),
  )
  return parseReducedMotion(output, platform)
}

export function parseReducedMotion(output: string, platform: NodeJS.Platform) {
  if (platform === "darwin") return output.trim() === "1"
  if (platform !== "win32") return output.trim() === "false"
  // SPI_GETCLIENTAREAANIMATION, "Animation effects" in Settings, is bit 1 of the mask's fifth byte.
  const mask = output.match(/REG_BINARY\s+([0-9A-F]{10})/i)?.[1]
  return mask !== undefined && (Number.parseInt(mask.slice(8), 16) & 2) === 0
}

function query(environment: Environment, platform: NodeJS.Platform): [string, string[]] {
  if (platform === "darwin") return ["/usr/bin/defaults", ["read", "com.apple.universalaccess", "reduceMotion"]]
  if (platform === "win32")
    return [
      path.win32.join(environment.SystemRoot ?? "C:\\Windows", "System32", "reg.exe"),
      ["query", "HKCU\\Control Panel\\Desktop", "/v", "UserPreferencesMask"],
    ]
  return ["gsettings", ["get", "org.gnome.desktop.interface", "enable-animations"]]
}

import { fileURLToPath } from "node:url"

export function scriptPath(base: string | URL, relative: string): string {
  return fileURLToPath(new URL(relative, base))
}

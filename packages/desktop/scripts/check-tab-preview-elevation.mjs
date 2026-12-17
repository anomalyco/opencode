#!/usr/bin/env node
// Contract for #71521: the native tab-preview popup card must use the shared
// floating elevation (same as the in-window fallback), not a hand-made inset ring.
// The native PopupHost panel clips outer shadows, so the view must also leave
// transparent padding for those drops (NATIVE_ELEVATION_PAD).

import fs from "node:fs"
import path from "node:path"
import { fileURLToPath } from "node:url"

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..")
const machine = fs.readFileSync(
  path.join(root, "apps/desktop/src/shell/view/tab_preview/machine.rs"),
  "utf8",
)
const card = fs.readFileSync(
  path.join(root, "apps/desktop/src/shell/view/tab_preview/card.rs"),
  "utf8",
)
const geometry = fs.readFileSync(
  path.join(root, "apps/desktop/src/shell/view/tab_preview/machine/geometry.rs"),
  "utf8",
)

const errors = []

if (!/NATIVE_ELEVATION_PAD/.test(card)) {
  errors.push("card.rs must define NATIVE_ELEVATION_PAD for native popup shadow room")
}
if (!/\.elevate\(\s*state\.pal\.floating\s*\)/.test(machine)) {
  errors.push("machine.rs popup_card_view must call .elevate(state.pal.floating)")
}
if (/Pal::ring_in/.test(machine) || /ring_in\(/.test(machine)) {
  errors.push("machine.rs must not use Pal::ring_in for the native popup card")
}
if (!/NATIVE_ELEVATION_PAD/.test(geometry)) {
  errors.push("geometry.rs must size/place the native popup with NATIVE_ELEVATION_PAD")
}

if (errors.length) {
  console.error("check-tab-preview-elevation: FAIL")
  for (const e of errors) console.error(`  - ${e}`)
  process.exit(1)
}

console.log("check-tab-preview-elevation: ok")

import snapshotText from "./snapshot.txt" with { type: "text" }
import type { CompiledSnapshot } from "../models-dev.js"

// Development and tests decode the committed raw snapshot directly. Production
// builds replace this module with a pre-normalized, gzipped payload so
// `snapshot.txt` is omitted from the bundle and boot skips normalization.
export const bundled: string | CompiledSnapshot = snapshotText

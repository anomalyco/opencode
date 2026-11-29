import { NativeError, type NativeBackend } from "./index.js"

const fail = (): never => {
  throw new NativeError(1, "opencode-native unavailable on this runtime")
}

export const native: NativeBackend = {
  available: () => false,
  abiVersion: fail,
  scanFind: fail,
  scanGrep: fail,
  skillScan: fail,
  createFileIndex: fail,
  openModelsFile: fail,
  openModelsJson: fail,
  shellScan: fail,
  astParse: fail,
  astQuery: fail,
  astScanDir: fail,
  countPatch: fail,
  alignLines: fail,
  memoryTrim: () => false,
  processMemoryInfo: () => ({ rss_bytes: 0, peak_rss_bytes: 0, data_bytes: 0 }),
}

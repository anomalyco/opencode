import { appendFile } from "node:fs/promises"

export default {
  id: "probe.cleanup",
  async setup() {
    await appendFile(process.env.CLEANUP_FILE, "setup\n")
    return async () => {
      await appendFile(process.env.CLEANUP_FILE, "cleanup-start\n")
      await appendFile(process.env.CLEANUP_FILE, "cleanup-end\n")
    }
  },
}

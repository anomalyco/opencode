import { redirect } from "@solidjs/router"

// The Customer Agreement incorporates the DPA "as set forth at https://opencode.ai/legal/dpa", so this
// address must keep answering. The Console hosts the signed-off PDF.
export async function GET() {
  return redirect("https://opencode.ai/console/legal/opencode-data-processing-agreement.pdf")
}

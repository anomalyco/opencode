import { defineCli } from "../../cli/run"
import { integrationRoutes, location, oauthRoutes, sink } from "./fixture"

const [connect, ...rest] = oauthRoutes("openai")
const notice = "Google's Unpaid Services Terms apply."

// `auth login --method <id>`: OAuth without a terminal, so no browser; the attempt's notice shows after its
// instructions, then the attempt completes and is released.
export default defineCli({
  args: ["auth", "login", "openai", "--method", "chatgpt"],
  env: sink,
  server: {
    routes: [
      ...integrationRoutes(),
      { ...connect, json: { location, data: { ...(connect.json as { data: object }).data, notice } } },
      ...rest,
    ],
  },
})

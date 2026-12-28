// `stats --year 2020 --project ""`: an empty project filters nothing and names all projects, as when it is
// omitted (#71304). The request log shows that neither client sends it.
import { defineCli } from "../../cli/run"
import { statsRoute, year2020 } from "./fixture"

export default defineCli({
  args: ["stats", "--year", "2020", "--project", ""],
  env: { TZ: "UTC" },
  server: { routes: [statsRoute(year2020)] },
})

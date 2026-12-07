// `machine update` errors and refusals: target validation, 409/503/400/404/403, and `--all` failure.
import { registered } from "../C.8/fixture"

const fail = (name: string, status: number, _tag: string, message: string, extra?: object) => ({
  method: "POST",
  path: `/api/experimental/machine/${name}/update`,
  status,
  json: { _tag, message, ...extra },
})
const online = { id: "offline", status: { type: "online", os: "linux", arch: "x64" } }
export default registered(
  [
    ["machine", "update"],
    ["machine", "update", "gpu", "--all"],
    ["machine", "update", "refused", "--to", "0.3.0"],
    ["machine", "update", "offline"],
    ["machine", "update", "badver", "--to", "nope"],
    ["machine", "update", "missing"],
    ["machine", "update", "disabled"],
    ["machine", "update", "--all"],
  ],
  [
    { path: "/api/experimental/machine", json: { data: [online] } },
    fail("refused", 409, "ConflictError", "refused's worker did not update: no update source", { resource: "refused" }),
    fail("offline", 503, "ServiceUnavailableError", "offline is offline", { service: "offline" }),
    fail("badver", 400, "InvalidRequestError", "not a version", { kind: "invalid_version", field: "version" }),
    fail("missing", 404, "MachineNotFoundError", 'No machine named "missing".', { machine: "missing" }),
    fail("disabled", 403, "ForbiddenError", "Machines are disabled"),
  ],
)

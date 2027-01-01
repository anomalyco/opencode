// `device update` errors and refusals: target validation, 409/503/400/404/403, and `--all` failure.
import { registered } from "../C.8/fixture"

const fail = (name: string, status: number, _tag: string, message: string, extra?: object) => ({
  method: "POST",
  path: `/api/experimental/device/${name}/update`,
  status,
  json: { _tag, message, ...extra },
})
const online = {
  id: "offline",
  role: "worker",
  kind: "worker",
  current: false,
  status: { type: "online", os: "linux", arch: "x64" },
}
export default registered(
  [
    ["device", "update"],
    ["device", "update", "gpu", "--all"],
    ["device", "update", "refused", "--to", "0.3.0"],
    ["device", "update", "offline"],
    ["device", "update", "badver", "--to", "nope"],
    ["device", "update", "missing"],
    ["device", "update", "disabled"],
    ["device", "update", "--all"],
  ],
  [
    { path: "/api/experimental/device", json: { data: [online] } },
    fail("refused", 409, "ConflictError", "refused's worker did not update: no update source", { resource: "refused" }),
    fail("offline", 503, "ServiceUnavailableError", "offline is offline", { service: "offline" }),
    fail("badver", 400, "InvalidRequestError", "not a version", { kind: "invalid_version", field: "version" }),
    fail("missing", 404, "DeviceNotFoundError", 'No device with id "missing".', { device: "missing" }),
    fail("disabled", 403, "ForbiddenError", "Devices are disabled"),
  ],
)

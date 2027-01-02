// The server's refusals: devices turned off (403), policy denial (403), and an already-paired device (409).
import { defineCli } from "../../cli/run"
import { env, info, register, script } from "../C.8/fixture"

export default defineCli({
  args: [],
  command: script([
    ["device", "list"],
    ["device", "add", "gpu"],
    ["device", "remove", "gpu", "--yes"],
  ]),
  env,
  server: {
    version: false,
    routes: [
      info([]),
      {
        path: "/api/experimental/device",
        status: 403,
        json: { _tag: "ForbiddenError", message: "Devices are disabled; enable experimental.devices" },
      },
      {
        method: "POST",
        path: "/api/experimental/device/add",
        status: 409,
        json: { _tag: "ConflictError", resource: "gpu", message: 'Device "gpu" already exists.' },
      },
      {
        method: "DELETE",
        path: "/api/experimental/device/gpu",
        status: 403,
        json: { _tag: "ForbiddenError", message: "Blocked by configuration policy: remote access is turned off" },
      },
    ],
  },
  setup: register,
})

// `device list` with no devices, and `device remove --yes` of an id the server does not know.
import { defineCli } from "../../cli/run"
import { env, info, register, script } from "../C.8/fixture"

export default defineCli({
  args: [],
  command: script([
    ["device", "list"],
    ["device", "remove", "x", "--yes"],
  ]),
  env,
  server: {
    version: false,
    routes: [
      info(["http://127.0.0.1:4096"]),
      { path: "/api/experimental/device", json: { data: [] } },
      {
        method: "DELETE",
        path: "/api/experimental/device/x",
        status: 404,
        json: { _tag: "DeviceNotFoundError", device: "x", message: 'No device with id "x".' },
      },
    ],
  },
  setup: register,
})

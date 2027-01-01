// `device add` with a name the server rejects (400 `invalid_name`), and another 400 that keeps the server's message.
import { defineCli } from "../../cli/run"
import type { Logged } from "../../lib/fake-server"
import { env, info, register, script } from "../C.8/fixture"

export default defineCli({
  args: [],
  command: script([
    ["link", "--name", "Bad"],
    ["link", "--name", "other"],
  ]),
  env,
  server: {
    version: false,
    routes: [
      info(["http://127.0.0.1:4096"]),
      {
        method: "POST",
        path: "/api/experimental/device/add",
        status: 400,
        json: (entry: Logged) =>
          (entry.body as { name: string }).name === "Bad"
            ? { _tag: "InvalidRequestError", kind: "invalid_name", message: "invalid device name" }
            : { _tag: "InvalidRequestError", message: "bad request" },
      },
    ],
  },
  setup: register,
})

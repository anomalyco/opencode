import { Form } from "@opencode/core/form"
import { Effect } from "effect"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { response } from "../location"

export const FormHandler = HttpApiBuilder.group(Api, "server.form", (handlers) =>
  handlers.handle(
    "form.list",
    Effect.fnUntraced(function* () {
      const form = yield* Form.Service
      return yield* response(form.list())
    }),
  ),
)

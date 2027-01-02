export * as ConfigExperimental from "./experimental.js"

import { Record, Schema, Struct } from "effect"
import { Machine } from "../machine.js"
import { NonNegativeInt, optional } from "../schema.js"
import { ConfigFlag } from "./flag.js"
import { ConfigModel } from "./model.js"
import { ConfigPolicy } from "./policy.js"

export class Info extends Schema.Class<Info>("ConfigExperimental.Info")({
  portable_shell_scanner: Schema.Boolean.pipe(optional).annotate({
    description: "Deprecated: the built-in shell permission scanner is now always enabled.",
  }),
  codemode_vm: Schema.Boolean.pipe(optional).annotate({
    description: "Deprecated: ignored because Code Mode always runs on the VM.",
  }),
  session_tools: Schema.Boolean.pipe(optional).annotate({
    description: "Deprecated: opencode.session.create and opencode.session.prompt are now always available in local sessions.",
  }),
  all_flags: Schema.Boolean.pipe(optional).annotate({
    description:
      "Enable all flags except opt-in-only flags on any build channel, like OPENCODE_FLAGS=all. Per-flag config settings take precedence over all_flags; false leaves the build defaults in effect.",
  }),
  ...Record.map(Struct.omit(ConfigFlag.registry, ["full_codemode"]), (description, key) =>
    Schema.Boolean.pipe(optional).annotate({
      description:
        ConfigFlag.optInOnly.has(key) || ConfigFlag.localOnly.has(key)
          ? description
          : `${description} Defaults to on in local and dev builds and off in releases.`,
    }),
  ),
  full_codemode: Schema.Union([Schema.Boolean, Schema.Record(Schema.String, Schema.Boolean)])
    .pipe(optional)
    .annotate({ description: ConfigFlag.registry.full_codemode }),
  video_generate: Schema.Union([
    Schema.Boolean,
    Schema.Struct({
      model: ConfigModel.Selection.pipe(optional).annotate({
        description:
          "Default model for the generate_video tool when the agent doesn't choose one, as providerID/modelID. Falls back to automatic selection when it isn't available.",
      }),
      duration: Schema.Int.check(Schema.isGreaterThan(0)).pipe(optional).annotate({
        description:
          "Default video length in seconds when the generate_video tool uses the configured model and the agent doesn't set one. Other models keep their own default.",
      }),
    }),
  ])
    .pipe(optional)
    .annotate({
      description:
        "Settings for the generate_video tool, which is offered while a connected provider has a video model.",
    }),
  part_rows: Schema.Boolean.pipe(optional).annotate({
    description:
      "Write each assistant part as its own session_part row instead of rewriting the whole message on every event. Defaults to true; set false to fall back to whole-message writes.",
  }),
  image_generate: Schema.Union([
    Schema.Boolean,
    Schema.Struct({
      model: ConfigModel.Selection.pipe(optional).annotate({
        description:
          "Default model for the generate_image tool when the agent doesn't choose one, as providerID/modelID. Falls back to automatic selection when it isn't available.",
      }),
    }),
  ])
    .pipe(optional)
    .annotate({
      description:
        "Settings for the generate_image tool, which is offered while a connected provider has an image model.",
    }),
  classify: Schema.Union([
    Schema.Boolean,
    Schema.Struct({
      model: ConfigModel.Selection.pipe(optional).annotate({
        description:
          "Default model for the classify tool when the agent doesn't choose one, as providerID/modelID. Falls back to automatic selection when it isn't available.",
      }),
    }),
  ])
    .pipe(optional)
    .annotate({
      description:
        "Settings for the classify tool, which is offered while a connected provider has a decision model.",
    }),
  subagent_depth: NonNegativeInt.pipe(optional).annotate({
    description: "Maximum subagent nesting depth. Defaults to 2.",
  }),
  location_idle_timeout: Schema.Union([Schema.DurationFromString, Schema.Literal(false)])
    .pipe(optional)
    .annotate({
      description:
        'How long a location can go without session activity before its services are unloaded. Running sessions and background jobs keep a location loaded. Set to false to never unload (default: "60 minutes")',
    }),
  device_relays: Schema.Array(Machine.RelayUrl).check(Schema.isMaxLength(16)).pipe(optional).annotate({
    description:
      "Custom blood-p2p relay server URLs (`wss://` or `ws://`) for device P2P connections. Omit to use the default relay, set to `[]` to disable P2P relay signaling and pairing, or provide one or more custom relay URLs.",
  }),
  policies: ConfigPolicy.Info.pipe(Schema.Array, optional).annotate({
    description: "Deprecated: use top-level policies. Ordered policies controlling access to configured resources",
  }),
}) {}

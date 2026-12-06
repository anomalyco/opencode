import { builtinCatalog } from "@opencode/plugin/gui/builtin"
import { Schema } from "effect"
import { Plugin, Store } from "@opencode/plugin/gui"
import en from "./i18n/en"
import pair from "./icons/pair.svg?raw"

export default Plugin.define({
  stores: {
    // The HTTPS address the user chose for pairing in place of remote access; null pairs through remote access.
    address: Store.global(Schema.Struct({ url: Schema.NullOr(Schema.String) }), { url: null }),
  },
  icons: { pair },
  i18n: builtinCatalog({
    en,
    zh: () => import("./i18n/zh"),
  }),
})

import { builtinCatalog } from "@opencode/plugin/gui/builtin"
import { Plugin, Store } from "@opencode/plugin/gui"
import { Schema } from "effect"
import { History } from "./history/visits"
import en from "./i18n/en"
import { SavedTabs } from "./saved-tabs"
import { SessionLinksStore } from "./session-links"

/**
 * The browser's preferences on this device.
 * - `links`: web links in a session open in the browser pane.
 * - `agentPages`: previews and the tabs the agent opens or focuses can open the pane and select their tab; defaults to true. Activity marks are independent.
 * - `advanced`: Settings › Browser shows its Advanced section open; closed until the person opens it.
 * - `welcomed`: the user imported sign-ins or declined the pane's offer, so the pane stops offering.
 */
const Preferences = Schema.Struct({
  links: Schema.Boolean,
  welcomed: Schema.Boolean,
  agentPages: Schema.optionalKey(Schema.Boolean),
  advanced: Schema.optionalKey(Schema.Boolean),
})

export default Plugin.define({
  stores: {
    // The last pages the browser showed, for the new tab page and their icons. One list for every session and server,
    // kept on this device. The history the address field searches, with every page, is main's (`history/store.ts`).
    history: Store.global(History, { visits: [] }),
    preferences: Store.global(Preferences, { links: true, welcomed: false }),
    // Each session's tabs as the desktop last reported them. A global store is loaded before setup, so the side strip
    // draws its stored tabs with these titles from its first render.
    tabs: Store.global(SavedTabs, { sessions: [] }),
    // Per-session links parsed from recent messages so switching back to a session shows them immediately.
    links: Store.global(SessionLinksStore, { sessions: [] }),
  },
  i18n: builtinCatalog({
    en,
    am: () => import("./i18n/am"),
    ar: () => import("./i18n/ar"),
    az: () => import("./i18n/az"),
    bg: () => import("./i18n/bg"),
    bn: () => import("./i18n/bn"),
    br: () => import("./i18n/br"),
    bs: () => import("./i18n/bs"),
    ca: () => import("./i18n/ca"),
    gl: () => import("./i18n/gl"),
    cs: () => import("./i18n/cs"),
    da: () => import("./i18n/da"),
    de: () => import("./i18n/de"),
    dv: () => import("./i18n/dv"),
    dz: () => import("./i18n/dz"),
    el: () => import("./i18n/el"),
    es: () => import("./i18n/es"),
    et: () => import("./i18n/et"),
    fa: () => import("./i18n/fa"),
    fi: () => import("./i18n/fi"),
    fo: () => import("./i18n/fo"),
    fr: () => import("./i18n/fr"),
    he: () => import("./i18n/he"),
    hi: () => import("./i18n/hi"),
    hr: () => import("./i18n/hr"),
    hu: () => import("./i18n/hu"),
    hy: () => import("./i18n/hy"),
    id: () => import("./i18n/id"),
    is: () => import("./i18n/is"),
    it: () => import("./i18n/it"),
    ja: () => import("./i18n/ja"),
    ka: () => import("./i18n/ka"),
    km: () => import("./i18n/km"),
    ko: () => import("./i18n/ko"),
    lo: () => import("./i18n/lo"),
    lt: () => import("./i18n/lt"),
    lv: () => import("./i18n/lv"),
    mk: () => import("./i18n/mk"),
    mn: () => import("./i18n/mn"),
    ms: () => import("./i18n/ms"),
    my: () => import("./i18n/my"),
    ne: () => import("./i18n/ne"),
    nl: () => import("./i18n/nl"),
    no: () => import("./i18n/no"),
    pa: () => import("./i18n/pa"),
    pl: () => import("./i18n/pl"),
    ro: () => import("./i18n/ro"),
    ru: () => import("./i18n/ru"),
    si: () => import("./i18n/si"),
    sk: () => import("./i18n/sk"),
    sl: () => import("./i18n/sl"),
    sq: () => import("./i18n/sq"),
    sr: () => import("./i18n/sr"),
    sv: () => import("./i18n/sv"),
    tg: () => import("./i18n/tg"),
    th: () => import("./i18n/th"),
    tk: () => import("./i18n/tk"),
    tr: () => import("./i18n/tr"),
    uk: () => import("./i18n/uk"),
    ur: () => import("./i18n/ur"),
    uz: () => import("./i18n/uz"),
    vi: () => import("./i18n/vi"),
    zh: () => import("./i18n/zh"),
    zht: () => import("./i18n/zht"),
  }),
})

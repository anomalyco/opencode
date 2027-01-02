export const LOCALES = [
  "en",
  "zh",
  "zht",
  "ko",
  "de",
  "es",
  "fr",
  "it",
  "da",
  "ja",
  "pl",
  "ru",
  "uk",
  "ar",
  "no",
  "br",
  "th",
  "tr",
] as const

export type Locale = (typeof LOCALES)[number]

export const LOCALE_COOKIE = "oc_locale" as const
export const LOCALE_HEADER = "x-opencode-locale" as const

const LABEL = {
  en: "English",
  zh: "简体中文",
  zht: "繁體中文",
  ko: "한국어",
  de: "Deutsch",
  es: "Español",
  fr: "Français",
  it: "Italiano",
  da: "Dansk",
  ja: "日本語",
  pl: "Polski",
  ru: "Русский",
  uk: "Українська",
  ar: "العربية",
  no: "Norsk",
  br: "Português (Brasil)",
  th: "ไทย",
  tr: "Türkçe",
} satisfies Record<Locale, string>

const TAG = {
  en: "en",
  zh: "zh-Hans",
  zht: "zh-Hant",
  ko: "ko",
  de: "de",
  es: "es",
  fr: "fr",
  it: "it",
  da: "da",
  ja: "ja",
  pl: "pl",
  ru: "ru",
  uk: "uk",
  ar: "ar",
  no: "no",
  br: "pt-BR",
  th: "th",
  tr: "tr",
} satisfies Record<Locale, string>

export function fix(pathname: string) {
  if (pathname.startsWith("/")) return pathname
  return `/${pathname}`
}

export function parseLocale(value: unknown): Locale | null {
  if (typeof value !== "string") return null
  if ((LOCALES as readonly string[]).includes(value)) return value as Locale
  return null
}

export function fromPathname(pathname: string) {
  return parseLocale(fix(pathname).split("/")[1])
}

export function strip(pathname: string) {
  const locale = fromPathname(pathname)
  if (!locale) return fix(pathname)

  const next = fix(pathname).slice(locale.length + 1)
  if (!next) return "/"
  if (next.startsWith("/")) return next
  return `/${next}`
}

export function label(locale: Locale) {
  return LABEL[locale]
}

export function tag(locale: Locale) {
  return TAG[locale]
}

export function dir(locale: Locale) {
  if (locale === "ar") return "rtl"
  return "ltr"
}

function match(input: string): Locale | null {
  const value = input.trim().toLowerCase()
  if (!value) return null

  // Match the primary subtag only, so a tag like `frr` (Northern Frisian) is not read as French.
  const primary = value.split(/[-_]/)[0]

  if (primary === "zh") {
    if (value.includes("hant") || value.includes("-tw") || value.includes("-hk") || value.includes("-mo")) return "zht"
    return "zh"
  }

  if (primary === "ko") return "ko"
  if (primary === "de") return "de"
  if (primary === "es") return "es"
  if (primary === "fr") return "fr"
  if (primary === "it") return "it"
  if (primary === "da") return "da"
  if (primary === "ja") return "ja"
  if (primary === "pl") return "pl"
  if (primary === "ru") return "ru"
  if (primary === "uk") return "uk"
  if (primary === "ar") return "ar"
  if (primary === "tr") return "tr"
  if (primary === "th") return "th"
  if (primary === "pt") return "br"
  if (primary === "no" || primary === "nb" || primary === "nn") return "no"
  if (primary === "en") return "en"
  return null
}

export function detectFromLanguages(languages: readonly string[]) {
  for (const language of languages) {
    const locale = match(language)
    if (locale) return locale
  }
  return "en" satisfies Locale
}

export function detectFromAcceptLanguage(header: string | null) {
  if (!header) return "en" satisfies Locale

  const items = header
    .split(",")
    .map((raw) => raw.trim())
    .filter(Boolean)
    .map((raw) => {
      const parts = raw.split(";").map((x) => x.trim())
      const lang = parts[0] ?? ""
      const q = parts
        .slice(1)
        .find((x) => x.startsWith("q="))
        ?.slice(2)
      const parsed = q ? Number.parseFloat(q) : 1
      return {
        lang,
        q: Number.isFinite(parsed) ? parsed : 1,
      }
    })
    .sort((a, b) => b.q - a.q)

  for (const item of items) {
    // A quality of 0 means the client does not accept that language at all.
    if (!item.lang || item.lang === "*" || item.q <= 0) continue
    const locale = match(item.lang)
    if (locale) return locale
  }

  return "en" satisfies Locale
}

export function localeFromCookieHeader(header: string | null) {
  if (!header) return null

  const raw = header
    .split(";")
    .map((x) => x.trim())
    .find((x) => x.startsWith(`${LOCALE_COOKIE}=`))
    ?.slice(`${LOCALE_COOKIE}=`.length)

  if (!raw) return null
  return parseLocale(decodeURIComponent(raw))
}

export function cookie(locale: Locale) {
  return `${LOCALE_COOKIE}=${encodeURIComponent(locale)}; Path=/; Max-Age=31536000; SameSite=Lax`
}

export function clearCookie() {
  return `${LOCALE_COOKIE}=; Path=/; Max-Age=0; SameSite=Lax`
}

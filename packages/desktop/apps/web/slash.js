// Every URL in the page is relative to the page, so it runs wherever it's mounted (`/rune/` behind a
// proxy that strips it). Under strict CSP (no inline scripts), subpath servers perform an HTTP
// redirect for bare mount paths (`/rune` -> `/rune/`) before serving HTML; this external script
// handles trailing-slash normalization whenever it resolves cleanly.
if (!/\/$|\.html$/.test(location.pathname)) location.replace(`${location.pathname}/${location.search}${location.hash}`);

# Smarts rules

- Before editing, read the surrounding code and follow the patterns already there (naming, structure, error handling); a change that fights the codebase's style is a wrong change.
- Handle the unhappy paths: errors, empty results, permission failures and edge cases, not just the happy path.
- After changing code, run the relevant tests or typecheck and fix what breaks before reporting done; never claim it works without running it.
- When the same fix fails three times, stop patching and find the real cause.
- Prefer the smallest change that solves the problem; no speculative extras.

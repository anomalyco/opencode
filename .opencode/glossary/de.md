# de Glossary

## Sources

- PR #9817: https://github.com/anomalyco/opencode/pull/9817
- PR #77245: https://github.com/anomalyco/opencode/pull/77245

## Do Not Translate (Locale Additions)

- `OpenCode` (preserve casing in prose; keep `opencode` only in commands, package names, paths, or code)
- `OpenCode CLI`
- `CLI`, `TUI`, `MCP`, `OAuth`
- `MCP Apps` (the desktop feature name; keep as written)
- `Rewind` (the feature name in Settings › Developer; keep as written)
- Commands, flags, file paths, and code literals (keep exactly as written)

## Preferred Terms

These terms were settled in the German `rune.settings` review.

| English / context | Preferred | Notes |
| --- | --- | --- |
| `@` mention (noun) | `Erwähnung` | `rune.composer.mentions` already uses `Erwähnungen` |
| follow-up (noun) | `Folgenachricht` | Existing `settings.general.row.followUpBehavior.*` wording |
| turn (of a session) | `Runde` | Existing `settings.general.row.followUpBehavior.*` wording |
| queue (verb) | `in die Warteschlange stellen` | Noun: `Warteschlange` |
| steer (verb) | `steuern` | Existing `rune.command.prompt.submitAlternate` wording |
| shortcut | `Tastenkürzel` | Existing desktop catalog wording |
| modifier key | `Modifikatortaste` | Settled in this review |
| inline code | `Inline-Code` | The fill value only said `formatierter Code`; this fixes the meaning |
| subagent | `Subagent` (plural `Subagenten`) | Rune uses `Subagent`; older official strings still use `Unteragenten`, so do not mix them in new copy |
| tray (system tray) | `Tray` | Plattformneutral; `Infobereich` ist Windows-spezifisch. `Tray-Symbol` in der Beschreibung. |
| Recent (sidebar label) | `Kürzlich` | Existing `rune.navigation.sort.recent` |
| Needs attention (sidebar label) | `Benötigt deine Aufmerksamkeit` | Existing `rune.navigation.section.needsYou` |

## Guidance

- Prefer natural German phrasing over literal translation
- Keep tone clear and direct in UI labels and docs prose
- Preserve technical artifacts exactly: commands, flags, code, URLs, model IDs, and file paths

## Avoid

- Avoid translating product and protocol names that are fixed identifiers
- Avoid mixing multiple German terms for the same recurring UI action once a preferred term is established

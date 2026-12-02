# New navigation

The New navigation experiment (Settings → Experimental → New navigation, local and dev builds only). Ported from the
v4 Sessions prototype. Plan: `~/.opencode/plan/new-navigation-experiment.md`.

## How the pieces connect

- `contract.ts` holds every shared type: `NavigationSettings` and its option lists, `NavSession` (what the source
  produces), `ViewInput` → `ListView` (what the view produces), `NavigationGroups` and its operations, and
  `SeedInput`. Changes to it go through the lead.
- Settings live in `settings/model.tsx` under `settings.v3` → `navigation`: `settings.navigation.get()` and
  `.set(partial)`, `settings.general.newNavigation()` (switched on and offered) and
  `settings.general.newNavigationAvailable`.
- `source.ts` turns real sessions (session index, requests, busy state, notifications, tabs, pins) into a
  `ViewInput`. `view.ts` (`navigationView`) is pure and decides where each row appears.
- `list.tsx` and `row.tsx` render a `ListView` in Sessions mode; `tabs.tsx` renders side or top tabs with manual
  groups from `groups.ts` (`Persist.global("navigation.groups")`). Pins stay in `navigation.pins`.
- `settings-page.tsx` and `customize-menu.tsx` only read and write `NavigationSettings`.
- `seed.ts` (`seedNavigation`) runs once on first enable and maps the current layout to settings.
- `open-sessions.ts` shares each window's open rows (`Persist.global("navigation.open-sessions")`, synced), so
  auto-archive in any window or browser tab keeps what is open in all of them.
- `titlebar.tsx` switches to this sidebar while `settings.general.newNavigation()` is on.

Every visible string is an `en.ts` key under `navigation.*` (group colors use `common.color.*`).

## File ownership (PR 1)

| Owner | Files |
| --- | --- |
| Contract | `contract.ts`, `README.md`, settings schema in `settings/model.tsx`, `navigation.*` keys in `en.ts` |
| Gate + seed | gating in `settings/model.tsx`, `settings/experimental/experimental.tsx`, `seed.ts` (+ test) |
| Data + view | `source.ts`, `view.ts` (+ test) |
| Rows + list | `list.tsx`, `row.tsx`, `navigation.css` |
| Tabs | `tabs.tsx`, `groups.ts` (+ test) |
| Settings + Customize | `settings-page.tsx`, `customize-menu.tsx`, General settings wiring |
| Integration | `shell/titlebar/titlebar.tsx`, e2e, checks, screenshots |

## PR 2

`contract.ts` declares PR 2's pure operations as types (`ArchiveOps`, `HideOps`, `RowLayoutOps`, `ToggleRowAction`,
`NavigationMigrations`); each file exports them by name, typed from the contract, the way `groups.ts` does
(`export const moveItem: RowLayoutOps["moveItem"] = ...`). `AUTO_ARCHIVE_INTERVAL`, `autoArchiveDays` and
`NEXT_ATTENTION_COMMAND` are runtime values in the contract. `SessionRow.runningChildren` is optional.

| Owner | Files |
| --- | --- |
| Contract | `contract.ts`, `README.md`, new `navigation.*` and `command.*` keys in `en.ts`, the `hiddenUntilReply` field in `shell/state/session-preferences.ts` |
| A Archive | `archive.ts` (+ test): `ArchiveOps`, and the start + hourly auto-archive runner |
| B Hide until reply | `shell/state/session-preferences.ts` behaviour (`HiddenUntilReplyPreferences`), `hide.ts` (+ test): `HideOps` |
| C Row actions + Advanced | `settings-page.tsx` (Advanced section), `row-actions.tsx` (`toggleRowAction`, inline buttons), `navigation.css` |
| D Layout editor | `row-layout.ts` (+ test): `RowLayoutOps`, `layout-editor.tsx`, rendering from the layout in `row.tsx` |
| E Leftovers | `migrate.ts` (+ test) and its call in `settings/experimental/experimental.tsx`, the group header menu in `list.tsx`, Next needs you (`NEXT_ATTENTION_COMMAND`) |
| Integration | `sidebar.tsx`, `shell/titlebar/titlebar.tsx`, `source.ts` and `view.ts` hooks (pruned `hiddenUntilReply`, `runningChildren`), `settings/model.tsx` (`normalizeLayout` in `resolveNavigation`), e2e |

`list.tsx` belongs to E and `row.tsx` to D: D does not edit `list.tsx`. The list's `layout` getter already matches
`shownLayout`; Integration swaps it in. C does not edit `row.tsx`: inline buttons go through the existing
`NavigationRowActions.rowActions` slot, and menu items through `rowMenu`.
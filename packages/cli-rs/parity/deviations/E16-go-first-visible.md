# E16: Go-first reordering runs on resolved visible section rows

**TypeScript.** `DialogModel` (`packages/tui/src/component/dialog-model.tsx:210-219`) runs `goFirst` on the raw
`favorites` and `recents` preference lists before `toOptions` drops models absent from the current catalog and before
`recents` filters out items already shown in Favorites.

**Rust.** `Catalog::of` (`crates/tui/src/dialogs/model.rs`) runs `go_first` on the resolved, visible rows of each
section, after unavailable entries and Favorites-in-Recent have been filtered out. Visible twin pairs and search results
order the same way as TypeScript.

**Reason.** #70490 specifies that the Go copy lists first where both appear together and that setups without Go stay
unchanged. Reordering raw preferences allows a stale `opencode-go` entry (after Go is disconnected) or a twin moved to
Favorites to pull a lone row ahead of earlier unrelated entries, changing default selection.

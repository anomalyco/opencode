// opencode-native's own flags, which the TypeScript CLI does not have: the root's `--no-plugins`
// (`parity/deviations/D01-no-plugins.md`) and `upgrade --check` (`D01-upgrade.md`). Each shell's script names them on
// lines of their own, which the first and third masks take out of both sides before they are compared. Bash also
// declares a "used" variable for each flag: `--no-plugins` is the root's seventh, so the second mask drops `_used_6`
// where it ends a declaration, and `--check` is the second of `upgrade` and of its alias `update`, whose declarations
// follow the case of `--method`'s choices, so the last mask drops `_used_1` there. Every other line keeps its place
// and numbering.
export const ownFlags = [
  { pattern: /^.*\bno-plugins\b.*\n/gm, replacement: "" },
  { pattern: / _used_6=""$/gm, replacement: "" },
  { pattern: /^.*(--check\b|\bcheck no-check\b).*\n/gm, replacement: "" },
  { pattern: /('winget'\n {6}return\n {6};;\n {2}esac\n\n {2}local _used_0="") _used_1=""/g, replacement: "$1" },
]

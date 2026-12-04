# ko Glossary

## Sources

- PR #9817: https://github.com/anomalyco/opencode/pull/9817

## Do Not Translate (Locale Additions)

- `OpenCode` (preserve casing in prose; keep `opencode` only in commands, package names, paths, or code)
- `OpenCode CLI`
- `CLI`, `TUI`, `MCP`, `OAuth`
- Commands, flags, file paths, and code literals (keep exactly as written)

## Preferred Terms

Use the loanword developers already say, and keep one Korean term per English term.

- worktree → `워크트리` (not `작업 트리` / `작업 공간`)
- workspace → `워크스페이스`
- provider → `프로바이더` (not `공급자`)
- subagent → `서브에이전트`
- command → `명령어` (the command palette stays `명령 팔레트`)
- shell → `Shell`
- variant → `Variant`
- custom → `커스텀`, customize → `커스터마이징`
- toggle → `토글`
- review → `검토` (not `리뷰`)
- thinking → `생각`
- exit code → `종료 코드`
- merge → `머지`
- queue → `큐`
- config → `설정`
- details → `상세 정보`
- loading → `로딩 중`; failed to load → `불러올 수 없습니다`
- reload → `새로고침`
- timed out / took too long → `시간이 초과되었습니다`
- third-party → `서드파티`
- license → `라이선스`
- integration → `연동`

## Guidance

- Prefer natural Korean phrasing over literal translation
- Keep tone clear and direct in UI labels and docs prose
- Preserve technical artifacts exactly: commands, flags, code, URLs, model IDs, and file paths

## Avoid

- Avoid translating product and protocol names that are fixed identifiers
- Avoid mixing multiple Korean terms for the same recurring UI action once a preferred term is established
- Avoid exposing particle pairs such as `을(를)` or `이(가)` next to a placeholder; add a noun after it instead (`{{name}} 서버가`)
- Avoid dictionary-form verbs and bare modifiers as labels (`찾다`, `고급의`); use noun forms (`검색`, `고급`)

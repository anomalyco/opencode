# Poke Code fork changelog

Changes from upstream opencode, newest first.

## December 9, 2026

- Major overhaul: the core is back to opencode, restored from the opencode-base backup branch with the freebuff-core era kept in history (through commit 28285956). The addon is live config again: keyless Google sign-in (jenslys/opencode-gemini-auth), Gemini 3.8 Flash everywhere with warming on, the speed and smarts rules, the tableboard agent, /luau, /poke, /ship, the ship-systems skill and the pokecode theme. README rebuilt with the full this-fork treatment (spec block, built-ins detail with file paths, quick start, information block), free and unlimited as "no usage limits added by the fork; your Google quotas apply", and main is now the repo's default branch.

- Major overhaul: the core is back to opencode, restored from the opencode-base backup branch with the freebuff-core era kept in history (through commit 28285956). The addon is live config again: keyless Google sign-in (jenslys/opencode-gemini-auth), Gemini 3.8 Flash everywhere with warming on, the speed and smarts rules, the tableboard agent, /luau, /poke, /ship, the ship-systems skill and the pokecode theme. README rebuilt with the full this-fork treatment (spec block, built-ins detail with file paths, install, information block), free and unlimited as "no usage limits added by the fork; your Google quotas apply", and main is now the repo's default branch.

- Code base swapped: the fork's source is now the freebuff code base (CodebuffAI/freebuff, Apache-2.0, TypeScript), fetched and reset onto main in one commit. The opencode base is preserved on the `opencode-base` branch, the fork's .opencode/ config, FORK-CHANGELOG.md and README are kept, and Freebuff's own README is kept as FREEBUFF-README.md. The freebuff remote now points the fork's sync at CodebuffAI/freebuff.
- Freebuff code base: the README's base sections now describe Freebuff Code instead of OpenCode (install with `npm install -g freebuff`, agents on free models with remote sessions and free cloud VMs, docs at freebuff.com/docs, code base and contributing at CodebuffAI/codebuff, community Discord), and the quick start points at the Freebuff install.
- Updated description with safety and website: the description now names the ship-systems skill's alarm and safety systems, and the repo's website link points to https://freebuff.com/.
- Major revamp and updated description: the config wires the luau-lsp language server for .luau and .lua files (it activates once luau-lsp is installed, giving typed diagnostics to every agent), the smarts rules joined the built-ins docs, and the repo description now names the speed and smarts rules and /ship.
- Smarter at coding: a new .opencode/rules/smarts.md loaded for every agent (follow the codebase's existing patterns, handle unhappy paths, run tests before claiming done, find root causes over repeat patches, smallest change that works).
- Made it code faster still: model warming is on (`"warming": true`), so keep-alive requests keep the model cache hot between turns, and the speed rules gained four more (grep-targeted reads, chained shell commands, no redundant re-runs).
- Major revamp systems: a new `/ship` command that scaffolds Cruise Ship Simulator Luau modules straight from the ship-systems skill architecture, and the tableboard agent now loads the skill whenever a task touches ship alarms or safety systems.
- Information: the README's fork section gained an Information block answering the five most common questions (free, keyless, one model everywhere, no Safety Mark 58, upstream sync).
- Updated description: the repo description now names free, unlimited and keyless, Gemini 3.8 Flash everywhere, the speed rules, the built-in Luau tooling, the pokecode theme and the upstream sync.
- Detail: the README's fork section now documents every built-in in its own paragraph (tableboard agent, /luau, /poke, ship-systems skill, speed rules, pokecode theme), each with its file path.
- Upgrades to coding speed: a new .opencode/rules/speed.md loaded for every agent (batch reads, one-pass multi-file edits, no re-reading unchanged files, terse replies), so tasks take fewer turns on the fast Flash tier.
- Major upgrades with improvements: the one-format spec block and config header now list every built-in extra (Luau copilot agent, /luau, /poke, ship-systems skill, pokecode theme), so the whole fork reads in one place.
- Improvements: a Quick start block in the README (install, Google sign-in, pokecode theme, /poke and /luau pointers).
- Upgrades: a `/poke` command that reports the fork's state in one format, and the translator now keeps "Poke Code" and "Tableboard Studios" untranslated in every locale.
- New features: a `ship-systems` skill (Cruise Ship Simulator alarm and safety-system architecture for the Spirit class).
- New features: a `tableboard` agent (Roblox Luau copilot for Tableboard Studios projects) and a `/luau` command (Roblox-specific code review), both on Gemini 3.8 Flash.
- Brand: fork renamed Poke Code, by Roblox Tableboard Studios, with its own amber-on-navy theme (pokecode) set as the default.
- One format: the whole fork identity lives in one labeled spec block in the README and as a comment header in the config.
- Free, keyless, unlimited: Google sign-in auth plugin (jenslys/opencode-gemini-auth), no API key, no fork-side usage caps.
- Systems: every agent and command definition moved to google/gemini-3.8-flash; small_model set the same; share links disabled; auto-update on.
- Revamp: main synced with the latest upstream dev.
- Removed the Safety Mark 58 plugin entirely.

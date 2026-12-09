<p align="center">
  <a href="https://opencode.ai">
    <picture>
      <source srcset=".github/assets/logo-ornate-dark.svg" media="(prefers-color-scheme: dark)">
      <source srcset=".github/assets/logo-ornate-light.svg" media="(prefers-color-scheme: light)">
      <img src=".github/assets/logo-ornate-light.svg" alt="OpenCode logo">
    </picture>
  </a>
</p>
<p align="center">The open source AI coding agent.</p>
<p align="center">
  <a href="https://opencode.ai/discord"><img alt="Discord" src="https://img.shields.io/discord/1391832426048651334?style=flat-square&label=discord" /></a>
  <a href="https://www.npmjs.com/package/@opencode/cli"><img alt="npm" src="https://img.shields.io/npm/v/@opencode/cli?style=flat-square" /></a>
  <a href="https://github.com/anomalyco/opencode/actions/workflows/release.yml"><img alt="Build status" src="https://img.shields.io/github/actions/workflow/status/anomalyco/opencode/release.yml?style=flat-square&branch=dev" /></a>
</p>

<p align="center">
  <a href="README.md">English</a> |
  <a href="README.zh.md">简体中文</a> |
  <a href="README.zht.md">繁體中文</a> |
  <a href="README.ko.md">한국어</a> |
  <a href="README.de.md">Deutsch</a> |
  <a href="README.es.md">Español</a> |
  <a href="README.fr.md">Français</a> |
  <a href="README.it.md">Italiano</a> |
  <a href="README.da.md">Dansk</a> |
  <a href="README.ja.md">日本語</a> |
  <a href="README.pl.md">Polski</a> |
  <a href="README.ru.md">Русский</a> |
  <a href="README.bs.md">Bosanski</a> |
  <a href="README.ar.md">العربية</a> |
  <a href="README.no.md">Norsk</a> |
  <a href="README.br.md">Português (Brasil)</a> |
  <a href="README.th.md">ไทย</a> |
  <a href="README.tr.md">Türkçe</a> |
  <a href="README.uk.md">Українська</a> |
  <a href="README.bn.md">বাংলা</a> |
  <a href="README.gr.md">Ελληνικά</a> |
  <a href="README.vi.md">Tiếng Việt</a>
</p>

[![OpenCode Terminal UI](services/site/public/v1/docs/assets/lander/screenshot.png)](https://opencode.ai)

---

## This fork

**Poke Code** is Roblox Tableboard Studios' fork of opencode. One format, the whole fork:

- Brand: Poke Code, by Roblox Tableboard Studios
- Model: Google Gemini 3.8 Flash everywhere (default, small model, background tasks, all agents and commands)
- Price: fully free and unlimited, no fork-side usage caps (your Google account's own Gemini quotas still apply)
- Auth: keyless, Google sign-in on first run, no API key to paste (via the `jenslys/opencode-gemini-auth` plugin)
- Extras: built-in Luau copilot agent, `/luau` review, `/poke` status command and a ship-systems skill for the Cruise Ship Simulator; share links disabled, auto-update on, no Safety Mark 58 plugin
- Sync: `main` tracks the latest upstream `dev`

### Quick start

1. Install Freebuff Code (below).
2. On first run, sign in with your Google account; no API key is needed (the `jenslys/opencode-gemini-auth` plugin handles it).
3. The config already sets Gemini 3.8 Flash everywhere and the pokecode theme. Type `/poke` anytime to see the fork's state, and `/luau` before committing Roblox changes.

### Built-ins, in detail

- The tableboard agent (`.opencode/agent/tableboard.md`): a Roblox Luau copilot subagent for Tableboard Studios projects. It covers typed Luau, performance, RemoteEvent validation, cleanup, and modular ship systems like alarms and safety systems for the Spirit class.
- `/luau` (`.opencode/command/luau.md`): reviews changed Luau files for Roblox-specific issues before you commit, on Gemini 3.8 Flash.
- `/poke` (`.opencode/command/poke.md`): prints the fork's state in one format (Brand, Model, Auth, Price, Extras, Sync), reading the config and FORK-CHANGELOG.md.
- The ship-systems skill (`.opencode/skills/ship-systems/SKILL.md`): the Cruise Ship Simulator alarm and safety-system architecture, including the Spirit class, the alarm state machine and server-authoritative state.
- The speed rules (`.opencode/rules/speed.md`): loaded for every agent; batch reads, one-pass multi-file edits, no re-reading unchanged files, terse replies.
- The smarts rules (`.opencode/rules/smarts.md`): loaded for every agent; follow existing patterns, handle unhappy paths, run tests before claiming done, smallest change that works.
- The Luau language server (`lsp.luau-lsp` in the config): wired for `.luau` and `.lua` files; once `luau-lsp` is installed on your machine, every agent gets typed diagnostics for free.
- The pokecode theme (`.opencode/themes/pokecode.json`): the amber-on-navy look, set as the default in `.opencode/tui.json`.

### Information

- Is it really free? Yes. The fork adds no caps, subscriptions or keys; sign in with Google and your account's own Gemini quotas apply.
- Does it need an API key? No. The `jenslys/opencode-gemini-auth` plugin handles Google sign-in on first run.
- Why one model everywhere? Google Gemini 3.8 Flash is the fast tier; the default, small model, background tasks and every agent and command run it, so behavior stays consistent.
- Where is Safety Mark 58? Not in this fork; it was removed deliberately and lives in the separate Tableboard Mark-LI repo.
- How does the upstream sync work? `main` tracks the latest upstream `dev`, and FORK-CHANGELOG.md lists what this fork changed on top.

### Installation

```bash
npm install -g freebuff
```

Then run `freebuff` in your project.

Desktop and mobile: [download from freebuff.com/code](https://freebuff.com/code) (macOS arm64 direct [installer](https://freebuff.com/api/desktop/download/mac-arm64)), or continue on the web with no install.

### Agents

Freebuff Code plans, edits, runs and checks your code on free models. Highlights:

- **One session, every screen**: start at your desk, then steer the same session from your phone with remote sessions.
- **Free cloud VMs and browsers**: it keeps building after your laptop closes and tests pages with a real browser.
- **Team sharing**: share a project and everyone joins the same chats and code, live.

Start it with `freebuff` in any repo.

### Documentation

For more info on how to configure Freebuff Code, [**head over to the docs**](https://freebuff.com/docs).

### Contributing

Freebuff Code's code base lives at [github.com/CodebuffAI/codebuff](https://github.com/CodebuffAI/codebuff). Read its contributing docs there before submitting a pull request.

### Building on Freebuff

If you are working on a project related to Freebuff and using "freebuff" as part of its name, for example "freebuff-dashboard", add a note to your README clarifying that it is not built by the Freebuff team and is not affiliated with them in any way. This repo, Poke Code, is likewise not built by and not affiliated with the Freebuff or OpenCode teams.

---

**Join our community** [Discord](https://discord.gg/yXG3w7wxfs) | [GitHub](https://github.com/CodebuffAI/codebuff)

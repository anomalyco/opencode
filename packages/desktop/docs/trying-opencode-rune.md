# Trying OpenCode (Rune)

**OpenCode (Rune)** is the native desktop client for macOS, Windows, and Linux (`apps/desktop`) built on Rune. You can keep the `dev` build installed for daily work and install pull-request builds side by side whenever you want to test a change.

## 1. Install the `dev` build

1. Download the blue **OpenCode Dev** package for your platform (full target table in [docs/releasing.md](releasing.md)):
   - **macOS (Apple Silicon):** [`opencode-desktop-mac-arm64.dmg`](https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-mac-arm64.dmg) (drag **OpenCode Dev.app** into `/Applications`).
   - **macOS (Intel):** [`opencode-desktop-mac-x64.dmg`](https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-mac-x64.dmg).
   - **Windows (x64 / arm64):** [x64 setup](https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-win-x64.exe) · [arm64 setup](https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-win-arm64.exe).
   - **Linux (x64 / arm64):** [x64 AppImage](https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-linux-x86_64.AppImage) · [x64 DEB](https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-linux-amd64.deb) · [x64 RPM](https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-linux-x86_64.rpm) · [arm64 AppImage](https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-linux-arm64.AppImage) · [arm64 DEB](https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-linux-arm64.deb) · [arm64 RPM](https://opencode.ai/update/api/dev/desktop/opencode/opencode-desktop-linux-aarch64.rpm) (set `chmod +x` on AppImage files before launching).
2. Open **OpenCode Dev**. On launch it discovers an existing local OpenCode service in `service.json` or starts `opencode serve --service` automatically (from its bundled `opencode-cli` or your installed `opencode` CLI), matching the `opencode` CLI.

   **Sharing the background service with the CLI:** Desktop and the terminal `opencode` CLI share one background daemon registered at `<XDG_STATE_HOME or ~/.local/state>/opencode/service.json`. Packaged builds copy their bundled `opencode-cli` to `<app data>/cli/<version>-<arch>/` so a running daemon never locks the app install folder during updates, and require an exact version match with that bundled CLI. When the desktop app and your `PATH` CLI are on the same version, both reuse one server; when their versions differ (such as a `dev` desktop build alongside a `latest` CLI), whichever starts next replaces the registered daemon (handing off persistent terminals) rather than talking to a mismatched server.

On macOS, Windows, and Linux AppImage, **OpenCode Dev** checks `https://opencode.ai/update/api/dev/desktop/opencode` after launch and once an hour. When a new `dev` build is published, the app downloads and verifies the update in the background (with `ocpatch-v1` deltas when available) and switches to it on your next restart; DEB/RPM installs update manually. Opening the browser pane (`⌃⌘B` on macOS, `Ctrl+Alt+B` on Windows/Linux) downloads the Browser Engine sidecar from `https://anoma.ly/release` without GitHub sign-in (where published). The app also fetches it on its own once it has been idle for 30 seconds (throttled, and resumed if cut short), so the pane usually opens without a wait. Turn that off in **Settings › Download browser in the background**.

## 2. Try a pull request side by side

When desktop PR build packaging is enabled in `anomalyco/opencode` for pull requests touching `packages/desktop`, each PR posts links to a macOS Apple Silicon `.dmg` (`OpenCode-Rune-PR-<N>-macos-arm64.dmg`) and unsigned Windows setups (`OpenCode-Rune-PR-<N>-windows-x64-setup.exe`, `OpenCode-Rune-PR-<N>-windows-arm64-setup.exe`).

### macOS

1. Download the `.dmg` from the PR comment, drag **`OpenCode (Rune) · <branch>.app`** to `/Applications`, and run `xattr -cr "/Applications/OpenCode (Rune) · <branch>.app"` once before first open (PR builds are ad-hoc signed).
2. Look for the `#<N>` badge on its Dock icon and the branch name in its title. Each PR build has its own bundle ID (`anomaly.opencode-rune.pr.<N>`) and does not auto-update, so your `/Applications/OpenCode (Rune).app` from `dev` stays untouched.
3. Switch between **`OpenCode (Rune)`** and **`OpenCode (Rune) · <branch>`** with `⌘Tab` or the Dock. Both apps talk to the same local OpenCode server, so you can compare the same session in both builds.
4. Drag **`OpenCode (Rune) · <branch>.app`** to the Trash when you finish testing.

### Windows

1. Download the x64 or arm64 setup from the PR comment and run it (SmartScreen prompts once for unsigned PR builds: choose **More info**, then **Run anyway**).
2. It installs side by side as **`OpenCode (Rune) · <branch>`** with its own app identity and does not replace your `dev` install. Uninstall it from **Installed apps** when finished.

GitHub Actions deletes the hosted PR build automatically as soon as the PR merges or closes.

## 3. Send feedback with Scrawl (macOS)

Scrawl records your screen, voice, cursor clicks, and drawn marks into a bundle an agent or teammate can act on right away.

1. Install Scrawl once from [scrawl.kitlangton.com](https://scrawl.kitlangton.com) or with Homebrew:
   ```sh
   brew install --cask kitlangton/tap/scrawl
   ```
2. Focus the **OpenCode (Rune)** window you are testing and press `⌥⇧S` to start recording (or hold `⌥⇧S` to pick a single window).
3. Show the issue, draw on the part that looks wrong, explain what you expected out loud, and press `⌥⇧S` again to finish.
4. From Scrawl's review window, copy the capture or export an `.mp4`, then paste it on the PR thread or attach it to a GitHub issue with the PR number (shown on the Dock icon badge).

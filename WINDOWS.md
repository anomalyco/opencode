# Freebuff on Windows

## Install

**Freebuff Desktop**: download the Windows installer from [freebuff.com](https://freebuff.com).

**Freebuff CLI**:

1. Install Node.js 16 or later from https://nodejs.org.
2. Install Git for Windows. Freebuff runs commands with its bash.
   - Download it from https://git-scm.com/download/win, or run `winget install --id Git.Git --exact --source winget`
   - With Chocolatey, run `choco install git --yes`
3. Install Freebuff:

   ```powershell
   npm install -g freebuff
   ```

4. Start it in your project:

   ```powershell
   cd C:\path\to\your\project
   freebuff
   ```

---

## Troubleshooting

### "Failed to determine latest version" on first run

**Symptom**:

```powershell
PS C:\> freebuff
❌ Failed to determine latest version
Please check your internet connection and try again
```

**Cause**:
On first run, Freebuff reads the latest version from the npm registry and then downloads the binary from codebuff.com. This fails when a firewall, proxy, or VPN blocks those hosts.

**Solutions**:

1. **Set the `HTTPS_PROXY` environment variable** if you are behind a corporate proxy. Freebuff uses it for its own downloads.

   **PowerShell:**

   ```powershell
   $env:HTTPS_PROXY = "http://your-proxy-server:port"
   freebuff
   ```

   **CMD:**

   ```cmd
   set HTTPS_PROXY=http://your-proxy-server:port
   freebuff
   ```

   To make it permanent, add `HTTPS_PROXY` to your Windows system environment variables (Settings, System, Advanced, Environment Variables).

2. **Check network access**:

   ```powershell
   curl https://registry.npmjs.org/freebuff/latest
   ```

   If this fails, a network or firewall rule is blocking the registry.

3. **Configure the npm proxy** for the `npm install` step:

   ```powershell
   npm config set proxy http://your-proxy-server:port
   npm config set https-proxy http://your-proxy-server:port
   ```

   This only affects `npm install`. Freebuff's own downloads use `HTTPS_PROXY`.

4. **Allow `registry.npmjs.org`, `codebuff.com`, and `github.com`** in your firewall, or turn off the VPN while you install.

5. **Clear the npm cache and reinstall**:

   ```powershell
   npm cache clean --force
   npm uninstall -g freebuff
   npm install -g freebuff
   ```

---

### "Bash is required but was not found"

**Symptom**:

```
Bash is required but was not found on this Windows system.
```

**Cause**:
Agents write bash commands, so Freebuff runs them with bash. This error means Freebuff could not find a bash install. Git for Windows is the usual source.

**In Freebuff Desktop**: the app searches more places than the message above lists. When bash is missing, it shows a card before your first prompt instead of failing mid-turn. The message above comes from the CLI. The fix is the same in both, and the app finds a new install without a restart.

**Solutions**:

1. **Install Git for Windows** (recommended):
   - Download it from https://git-scm.com/download/win, or run
     `winget install --id Git.Git --exact --source winget`
   - Freebuff detects per-machine and per-user installs, Scoop and Chocolatey layouts, a `ProgramFiles` folder on a drive other than C:, and any install that puts `git.exe` on PATH. It looks for bash next to `git.exe`.
   - Works in PowerShell, CMD, and Git Bash

2. **Use WSL (Windows Subsystem for Linux)**:
   - WSL gives you a full Linux environment with native bash
   - Install it with `wsl --install` in an admin PowerShell
   - Run `freebuff` inside WSL
   - Freebuff never uses the WSL launcher at `C:\Windows\System32\bash.exe`. That file exists even without a Linux distro, and it fails with unclear errors when there is none.

3. **Set a custom bash path** (advanced):
   - Use this for an install in a custom folder that adds nothing to PATH (the installer's "Use Git from Git Bash only" option). Nothing overwrites or clears the value once you set it:

   ```powershell
   set CODEBUFF_GIT_BASH_PATH=C:\path\to\bash.exe
   ```

---

### Git commands fail

**Symptom**:
Git operations such as commit or rebase fail with syntax errors or unexpected behavior.

**Cause**:
Complex git commands can break on Windows path handling or shell escaping.

**Solutions**:

1. **Install Git for Windows** from https://git-scm.com/download/win. Freebuff runs commands with its `bash.exe`.
2. **Use WSL** for complex operations. Install it with `wsl --install` in an admin PowerShell and run `freebuff` inside WSL.

---

### The login browser window does not open

**Symptom**:

```
Caught exception: Error: Executable not found in $PATH: "start"
```

**Cause**:
Git Bash (MINGW64) has no `start` command on PATH, so Freebuff cannot open the browser.

**Solutions**:

1. **Open the login URL by hand**. Copy the full login URL that Freebuff prints, paste it into your browser, and finish logging in. The terminal then completes the login.
2. **Use PowerShell or CMD**. Both have the `start` command.

---

### Still having issues?

1. Search existing issues: https://github.com/CodebuffAI/freebuff/issues
2. Open a new issue: https://github.com/CodebuffAI/freebuff/issues/new
3. Ask in Discord: https://discord.gg/yXG3w7wxfs

Include this in your report:

- Windows version, from the `winver` command
- Your terminal: PowerShell, Git Bash, or CMD
- Node version, from `node --version`
- Freebuff version, from `freebuff --version`
- The full error message
- Steps to reproduce

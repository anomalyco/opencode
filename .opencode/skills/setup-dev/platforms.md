# Platform Setup & Troubleshooting

Load only the section matching the user's OS (or Nix).

## macOS

- **Xcode Command Line Tools** (C++ compiler, `git`, `python3`):
  ```bash
  xcode-select -p || xcode-select --install
  ```
- **Node.js 24** (pick whichever manager the user prefers):
  ```bash
  brew install node@24
  # or: fnm install 24 && fnm use 24
  # or: nvm install 24 && nvm use 24
  ```
- **Bun**:
  ```bash
  curl -fsSL https://bun.sh/install | bash
  # or if already installed and outdated:
  bun upgrade
  ```
- **GitHub CLI** (optional):
  ```bash
  brew install gh && gh auth login
  ```
- **Python `setuptools`** (only if `python3 -c "import setuptools"` fails and native builds need `node-gyp`):
  ```bash
  python3 -m pip install --user setuptools
  ```

## Linux

### Debian / Ubuntu

```bash
sudo apt-get update
sudo apt-get install -y git curl unzip build-essential pkg-config libssl-dev python3 python3-pip python3-setuptools
```

### Fedora

```bash
sudo dnf install -y git curl unzip gcc-c++ make pkgconf-pkg-config openssl-devel python3 python3-pip python3-setuptools
```

### Arch

```bash
sudo pacman -S --needed git curl unzip base-devel pkgconf openssl python python-pip python-setuptools
```

### Node.js 24 & Bun

```bash
# Node 24 via fnm (or nvm / distro package)
curl -fsSL https://fnm.vercel.app/install | bash
fnm install 24 && fnm use 24

# Bun
curl -fsSL https://bun.sh/install | bash
# or if outdated:
bun upgrade
```

### Playwright & Desktop on Linux

- Playwright system libraries:
  ```bash
  bunx playwright install chromium
  bunx playwright install-deps chromium
  ```
- If Electron desktop fails to launch with a SUID sandbox error on Ubuntu 24.04+, check `kernel.apparmor_restrict_unprivileged_userns` or run with `--no-sandbox` during local dev.

## Windows

Prefer **PowerShell** (or **Git Bash** for Unix-style scripts). Avoid mixing WSL and Windows checkouts across the same working directory.

1. **Git for Windows** (includes Git Bash):
   ```powershell
   winget install -e --id Git.Git
   git config --global core.longpaths true
   ```
2. **Node.js 24**:
   ```powershell
   winget install -e --id OpenJS.NodeJS.LTS
   # or: fnm install 24; fnm use 24
   ```
3. **Bun**:
   ```powershell
   powershell -c "irm bun.sh/install.ps1 | iex"
   # or if outdated:
   bun upgrade
   ```
4. **Native build tools** (only needed if `bun install` compiles a native addon):
   ```powershell
   winget install -e --id Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
   winget install -e --id Python.Python.3.12
   py -3 -m pip install setuptools
   ```
5. **GitHub CLI** (optional):
   ```powershell
   winget install -e --id GitHub.cli
   gh auth login
   ```
6. **Performance tip**: If `bun install` or `bun test` is noticeably slow on Windows, add Windows Defender exclusions for the repository folder and Bun's cache directory (`bun pm cache`).

## Nix

The repository includes a `flake.nix` devShell with `bun`, `nodejs`, `pkg-config`, `openssl`, and `git`:

```bash
nix develop
```

Verify `bun --version` inside the shell meets `package.json`'s `packageManager` (nixpkgs can occasionally lag behind `package.json`).

## Common Install Failures

| Symptom | Cause | Fix |
| --- | --- | --- |
| `ModuleNotFoundError: No module named 'distutils'` during `bun install` | Python 3.12+ removed `distutils`, which `node-gyp` imports | `python3 -m pip install setuptools` (or distro `python3-setuptools`), then re-run `bun install` |
| `node-pty` fails to spawn PTYs (`posix_spawnp failed`) on macOS/Linux | `spawn-helper` lost executable bit | `bun run --cwd packages/core fix-node-pty` |
| `bun run dev:desktop` fails with `node: command not found` | `packages/desktop/script/dev.ts` spawns `node` for `electron-vite` | Install Node.js 24 and ensure `node` is on `PATH` |
| `do not run tests from root` | Root `package.json` guards against running all tests at once | Run `bun test` inside a package directory (e.g. `cd packages/core && bun test`) |
| `bun` version mismatch / lockfile errors | Installed Bun is older than `packageManager` in root `package.json` | Run `bun upgrade` (or install the exact version from `package.json`) |

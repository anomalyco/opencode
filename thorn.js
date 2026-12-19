const bun = thorn.import("bun-bin@1.4.4")
const rg = thorn.import("ripgrep@16.0.0")
const version = "2.5.1"
const mac = thorn.platform === "darwin-arm64"
if (!mac && thorn.platform !== "linux-amd64") throw new Error("unsupported OpenCode platform")
const source = {
  url: `https://codeload.github.com/anomalyco/opencode/tar.gz/refs/tags/v${version}`,
  sha256: "b1caaf0d861e96c3e40bbb1063ed12c80d2042062d89899f53b9e2e2f5cd3aa7",
}

// Fetch dependencies: the only step with network access.
const deps = thorn.build({
  name: "opencode-deps",
  version,
  source,
  tools: [bun],
  network: true,
  script: `
    export BUN_INSTALL_CACHE_DIR="$out/bun-cache"
    mkdir -p "$BUN_INSTALL_CACHE_DIR"
    bun install --frozen-lockfile --ignore-scripts --filter ./ --filter ./packages/cli
    # Drop Bun's absolute cache-name symlinks; the lockfile rebuilds them offline.
    find "$BUN_INSTALL_CACHE_DIR" -type l | while IFS= read -r link; do rm -f "$link"; done
    find "$BUN_INSTALL_CACHE_DIR" -depth -type d -empty | while IFS= read -r dir; do rmdir "$dir" 2>/dev/null || true; done
  `,
})

// Compile offline from the fetched dependencies.
export default thorn.build({
  name: "opencode",
  version,
  source,
  tools: [bun, rg],
  env: {
    DEPS: deps.path(),
    OPENCODE_VERSION: version,
    OPENCODE_CHANNEL: "latest",
    OPENCODE_TARGET: mac ? "darwin-arm64" : "linux-x64-baseline",
    RG: rg.path("bin/rg"),
    RG_TARGET: mac ? "aarch64-apple-darwin" : "x86_64-unknown-linux-musl",
  },
  script: `
    mkdir -p "$PWD/.bun-cache"
    for entry in "$DEPS/bun-cache"/*; do
      ln -s "$entry" "$PWD/.bun-cache/\${entry##*/}"
    done
    export BUN_INSTALL_CACHE_DIR="$PWD/.bun-cache"
    bun install --offline --frozen-lockfile --ignore-scripts --filter ./ --filter ./packages/cli
    if [ "$(uname -s)" = Darwin ]; then
      export NODE_PATH="$PWD/packages/cli/node_modules:$PWD/node_modules:$PWD/node_modules/.bun/node_modules"
    fi
    cd packages/cli
    # Use the declared ripgrep rather than fetching a helper during compilation.
    grep -Fq 'const directory = path.resolve(import.meta.dirname, "..", ".cache", "ripgrep", ' script/ripgrep.ts || { echo "ripgrep.ts changed; update thorn.js" >&2; exit 1; }
    dir=".cache/ripgrep/16.0.0-$RG_TARGET/ripgrep-16.0.0-$RG_TARGET"
    mkdir -p "$dir" "$out/bin"
    cp "$RG" "$dir/rg"
    # bun-bin@1.4.4 is the baseline (non-AVX2) Linux build, matching linux-x64-baseline.
    grep -Fq 'const executablePath = await compileExecutable(item)' script/build.ts || { echo "build.ts changed; update thorn.js" >&2; exit 1; }
    sed 's/const executablePath = await compileExecutable(item)/const executablePath = process.execPath/' script/build.ts > script/thorn.ts
    bun --bun ./script/thorn.ts --single --skip-install --skip-web-ui
    cp "dist/cli-$OPENCODE_TARGET/bin/opencode" "$out/bin/opencode"
    chmod 755 "$out/bin/opencode"
    "$out/bin/opencode" --version | grep -Fx "opencode v$OPENCODE_VERSION"
  `,
})

const bun = thorn.import("bun@1.4.4")
const rg = thorn.import("ripgrep@16.0.0")
const version = "2.5.1"
const mac = thorn.platform === "darwin-arm64"
if (!mac && thorn.platform !== "linux-amd64") throw new Error("unsupported OpenCode platform")

export default thorn.build({
  name: "opencode",
  version,
  source: {
    url: `https://codeload.github.com/anomalyco/opencode/tar.gz/refs/tags/v${version}`,
    sha256: "b1caaf0d861e96c3e40bbb1063ed12c80d2042062d89899f53b9e2e2f5cd3aa7",
  },
  tools: [bun],
  vendor: { bun: [".", "packages/cli"] },
  env: {
    OPENCODE_VERSION: version,
    OPENCODE_CHANNEL: "latest",
    OPENCODE_TARGET: mac ? "darwin-arm64" : "linux-x64-baseline",
    RG: rg.path("bin/rg"),
    RG_TARGET: mac ? "aarch64-apple-darwin" : "x86_64-unknown-linux-musl",
  },
  script: `
    export BUN_INSTALL_CACHE_DIR="$PWD/.thorn-bun"
    bun install --offline --frozen-lockfile --ignore-scripts --filter ./ --filter ./packages/cli
    if [ "$(uname -s)" = Darwin ]; then
      export NODE_PATH="$PWD/packages/cli/node_modules:$PWD/node_modules:$PWD/node_modules/.bun/node_modules"
    fi
    cd packages/cli
    # Use the declared ripgrep rather than fetching a helper during compilation.
    grep -Fq 'const directory = path.resolve(import.meta.dirname, "..", ".cache", "ripgrep", ' script/ripgrep.ts
    dir=".cache/ripgrep/16.0.0-$RG_TARGET/ripgrep-16.0.0-$RG_TARGET"
    mkdir -p "$dir" "$out/bin"
    cp "$RG" "$dir/rg"
    # The pinned Bun executable already matches the target, including baseline x64.
    grep -Fq 'const executablePath = await compileExecutable(item)' script/build.ts
    sed 's/const executablePath = await compileExecutable(item)/const executablePath = process.execPath/' script/build.ts > script/thorn.ts
    bun --bun ./script/thorn.ts --single --skip-install --skip-web-ui
    cp "dist/cli-$OPENCODE_TARGET/bin/opencode" "$out/bin/opencode"
    chmod 755 "$out/bin/opencode"
    "$out/bin/opencode" --version | grep -Fx "opencode v$OPENCODE_VERSION"
  `,
})

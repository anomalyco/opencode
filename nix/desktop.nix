{
  lib,
  stdenv,
  stdenvNoCC,
  rustPlatform,
  fetchurl,
  fetchgit,
  pkg-config,
  nasm,
  xz,
  git,
  cacert,
  patchelf,
  makeBinaryWrapper,
  linkFarm,
  copyDesktopItems,
  makeDesktopItem,
  darwin,
  cctools,
  alsa-lib,
  at-spi2-core,
  aws-lc,
  cairo,
  cups,
  dbus,
  fontconfig,
  libGL,
  libdrm,
  libgbm,
  libx11,
  libxcb,
  libxcomposite,
  libxcursor,
  libxdamage,
  libxext,
  libxfixes,
  libxi,
  libxkbcommon,
  libxrandr,
  nspr,
  nss,
  openssl,
  pango,
  sqlite,
  vulkan-loader,
  wayland,
  zstd,
  opencode,
  rev ? "dirty",
  desktopHashes ?
    (lib.pipe ./hashes.json [
      builtins.readFile
      builtins.fromJSON
    ]).desktop,
}:
let
  stripRustLineComments =
    text:
    lib.concatStringsSep " " (
      builtins.filter (
        line: builtins.match "[[:space:]]*//.*" line == null
      ) (lib.splitString "\n" (lib.replaceStrings [ "\r" ] [ "" ] text))
    );
  flattenRust = path: " " + stripRustLineComments (builtins.readFile path);
  terminalBuildSupport = flattenRust ../packages/desktop/crates/terminal/build_support.rs;
  terminalBuildRs = flattenRust ../packages/desktop/crates/terminal/build.rs;

  extractRustConstOpt =
    name: text:
    let
      m = builtins.match ".*[[:space:]]const ${name}: &str =[[:space:]]*\"([^\"]+)\";.*" text;
    in
    if m == null then null else builtins.head m;

  extractRustConst =
    name: text:
    let
      v = extractRustConstOpt name text;
    in
    if v == null then
      throw "nix/desktop.nix: failed to parse `${name}` from packages/desktop/crates/terminal/build_support.rs"
    else
      v;

  ghosttyVersion = extractRustConst "GHOSTTY_VERSION" terminalBuildSupport;
  ghosttyTarballUrl = extractRustConst "GHOSTTY_TARBALL_URL" terminalBuildSupport;
  ghosttyTarballSha256 = extractRustConst "GHOSTTY_TARBALL_SHA256" terminalBuildSupport;
  zigVersion = extractRustConst "ZIG_VERSION" terminalBuildSupport;
  aroccGithub = extractRustConstOpt "AROCC_GITHUB" terminalBuildRs;

  mkGhosttyVtTarball =
    hash:
    fetchurl {
      url = ghosttyTarballUrl;
      inherit hash;
    };

  ghosttyVtTarball = mkGhosttyVtTarball (desktopHashes.ghosttyVtTarball or lib.fakeHash);

  zigArchiveNames = {
    "x86_64-linux" = "zig-x86_64-linux-${zigVersion}.tar.xz";
    "aarch64-linux" = "zig-aarch64-linux-${zigVersion}.tar.xz";
    "aarch64-darwin" = "zig-aarch64-macos-${zigVersion}.tar.xz";
  };

  extractZigSha256 =
    name:
    let
      escapedName = lib.escapeRegex name;
      m = builtins.match ".*url:[[:space:]]*\"[^\"]*/${escapedName}\",[[:space:]]*sha256:[[:space:]]*\"([0-9a-f]{64})\".*" terminalBuildSupport;
    in
    if m == null then
      throw "nix/desktop.nix: failed to parse Zig sha256 for `${name}` from packages/desktop/crates/terminal/build_support.rs"
    else
      builtins.head m;

  # Community mirrors from crates/terminal/build_support.rs first and ziglang.org last
  # (matching ZSF CI mirror policy). Range-capable (HTTP 206) mirrors lead and trail so
  # fetchurl's `-C -` can resume partial downloads if an earlier mirror aborts mid-file.
  zigMirrors = name: [
    "https://zig.squirl.dev/${name}"
    "https://zig.chainsafe.dev/${name}"
    "https://zigmirror.com/${name}"
    "https://zig.vortan.dev/zig/${name}"
    "https://zig.linus.dev/zig/${name}"
    "https://pkg.alexrp.com/zig/${name}"
    "https://pkg.earth/zig/${name}"
    "https://pkg.hexops.org/zig/${name}"
    "https://zig.karearl.com/zig/${name}"
    "https://zig.savalione.com/${name}"
    "https://zig.mirror.mschae23.de/zig/${name}"
    "https://zig.bcr.ist/${name}"
    "https://ziglang.freetls.fastly.net/${name}"
    "https://ziglang.org/download/${zigVersion}/${name}"
  ];

  mkZigArchive =
    system: hash:
    let
      name =
        zigArchiveNames.${system}
          or (throw "Unsupported build platform for zig ${zigVersion}: ${system}");
    in
    fetchurl {
      urls = zigMirrors name;
      inherit hash;
      # Match build_support.rs TLS/size guards (ZIG_ARCHIVE_MAX_BYTES = 128 MiB) and fail over
      # on dead or stalled mirrors without cutting off users on slow connections. Do not pass
      # --remove-on-error because nixpkgs fetchurl passes -C - (mutually exclusive in curl).
      curlOptsList = [
        "--proto"
        "=https"
        "--proto-redir"
        "=https"
        "--tlsv1.2"
        "--max-filesize"
        "134217728"
        "--retry"
        "0"
        "--connect-timeout"
        "15"
        "--speed-limit"
        "1024"
        "--speed-time"
        "30"
      ];
    };

  zigArchive = mkZigArchive stdenv.buildPlatform.system (
    desktopHashes.zig.${stdenv.buildPlatform.system} or lib.fakeHash
  );

  zigToolchain = stdenvNoCC.mkDerivation {
    pname = "zig";
    version = zigVersion;
    src = zigArchive;
    nativeBuildInputs = [ xz ];
    dontConfigure = true;
    dontBuild = true;
    dontFixup = true;
    installPhase = ''
      mkdir -p "$out"
      cp -R ./* "$out/"
    '';
  };

  # Pre-fetched Zig global package cache (`p/*.tar.gz`) for libghostty-vt.
  # Zig 0.17+ writes deterministic tar+gzip archives (mtime=0, mode=0664, sorted POSIX paths).
  mkGhosttyVtZigCache =
    hash:
    stdenvNoCC.mkDerivation {
      pname = "ghostty-vt-zig-cache";
      version = ghosttyVersion;
      src = ghosttyVtTarball;

      nativeBuildInputs = [
        git
        cacert
      ];

      impureEnvVars = lib.fetchers.proxyImpureEnvVars ++ [
        "GIT_PROXY_COMMAND"
        "SOCKS_SERVER"
      ];

      dontConfigure = true;
      dontFixup = true;

      buildPhase = ''
        export HOME="$TMPDIR"
        export SSL_CERT_FILE="${cacert}/etc/ssl/certs/ca-bundle.crt"
        export ZIG_GLOBAL_CACHE_DIR="$TMPDIR/zig-cache"
        mkdir -p "$ZIG_GLOBAL_CACHE_DIR"

        ${lib.optionalString (aroccGithub != null) ''
          # Mirror fallback matching crates/terminal/build.rs prefetch_arocc.
          ${zigToolchain}/zig fetch "${aroccGithub}" || true
        ''}

        # `--help` runs full `configure` (resolving all eager + lazy dependencies for these flags)
        # and exits cleanly without compiling object files.
        ${zigToolchain}/zig build \
          -Demit-lib-vt=true \
          -Doptimize=ReleaseFast \
          -Dsimd=true \
          -Dtarget=x86_64-linux-gnu.2.31 \
          -Dcpu=baseline \
          -Dversion-string=${ghosttyVersion} \
          -Dapp-runtime=none \
          -Demit-xcframework=false \
          -Demit-themes=false \
          --cache-dir "$TMPDIR/local-cache" \
          --prefix "$TMPDIR/prefix" \
          --help >/dev/null
      '';

      installPhase = ''
        mkdir -p "$out/p"
        cp "$TMPDIR/zig-cache"/p/*.tar.gz "$out/p/"
      '';

      outputHashAlgo = "sha256";
      outputHashMode = "recursive";
      outputHash = hash;
    };

  ghosttyVtZigCache = mkGhosttyVtZigCache (desktopHashes.ghosttyVtZigCache or lib.fakeHash);

  extractRawGitUrl =
    source:
    let
      withoutPrefix = lib.removePrefix "git+" source;
      withoutFrag = builtins.head (lib.splitString "#" withoutPrefix);
    in
    builtins.head (lib.splitString "?" withoutFrag);

  normalizeGitUrl =
    source:
    let
      withoutSlash = lib.removeSuffix "/" (extractRawGitUrl source);
    in
    lib.removeSuffix ".git" withoutSlash;

  extractGitRev =
    source:
    let
      parts = lib.splitString "#" source;
    in
    if builtins.length parts < 2 then
      throw "nix/desktop.nix: Cargo.lock git source missing `#<rev>` fragment: ${source}"
    else
      lib.last parts;

  cargoLockData = builtins.fromTOML (builtins.readFile ../packages/desktop/Cargo.lock);
  gitPackages = builtins.filter (
    pkg: lib.hasPrefix "git+" (pkg.source or "")
  ) (cargoLockData.package or [ ]);

  # Match nixpkgs importCargoLock's `namesGitShas` (builtins.listToAttrs keeps the first entry on collision).
  namesGitShas = builtins.listToAttrs (
    map (pkg: {
      name = "${pkg.name}-${pkg.version}";
      value = extractGitRev pkg.source;
    }) gitPackages
  );

  # Group by commit SHA (matching nixpkgs importCargoLock's `gitShaOutputHash`) so equivalent URL
  # spellings (?branch= vs ?rev=, .git vs no .git) deduplicate and multiple revisions of the same repo work.
  gitPackageGroups = builtins.attrValues (builtins.groupBy (pkg: extractGitRev pkg.source) gitPackages);

  cargoGitSpecs = lib.imap0 (
    idx: group:
    let
      first = builtins.head group;
      rawUrl = extractRawGitUrl first.source;
      repoUrl = normalizeGitUrl first.source;
      gitRev = extractGitRev first.source;
      id = "${repoUrl}#${gitRev}";
      matchingPkgs = builtins.filter (
        pkg: (namesGitShas."${pkg.name}-${pkg.version}" or null) == gitRev
      ) group;
      representative =
        if matchingPkgs != [ ] then
          builtins.head matchingPkgs
        else
          throw "nix/desktop.nix: every crate in ${id} shares a name-version with another git revision in packages/desktop/Cargo.lock";
    in
    {
      key = toString idx;
      inherit id repoUrl;
      rev = gitRev;
      nameVer = "${representative.name}-${representative.version}";
      updater = fetchgit {
        url = rawUrl;
        rev = gitRev;
        fetchSubmodules = true;
        hash = lib.fakeHash;
      };
    }
  ) gitPackageGroups;

  cargoOutputHashes = builtins.listToAttrs (
    map (s: {
      name = s.nameVer;
      value = (desktopHashes.cargoGit or { }).${s.id} or lib.fakeHash;
    }) cargoGitSpecs
  );

  # Lightweight FOD updater metadata and derivations used by bot-nix-hashes.yml.
  # Archive hashes (Ghostty tarball and Zig toolchains) are derived from build_support.rs's checked-in
  # SHA-256 pins and verified against upstream downloads; Git sources and ghosttyVtZigCache are discovered via fakeHash.
  updaters = {
    pinnedArchiveSha256 = {
      ghosttyVtTarball = ghosttyTarballSha256;
      zig = builtins.mapAttrs (_: name: extractZigSha256 name) zigArchiveNames;
    };
    inherit ghosttyVtTarball;
    zig = builtins.mapAttrs (sys: _: mkZigArchive sys (desktopHashes.zig.${sys} or lib.fakeHash)) zigArchiveNames;
    ghosttyVtZigCache = mkGhosttyVtZigCache lib.fakeHash;
    cargoGitMeta = map (s: { inherit (s) key id repoUrl rev; }) cargoGitSpecs;
    cargoGit = builtins.listToAttrs (
      map (s: {
        name = s.key;
        value = s.updater;
      }) cargoGitSpecs
    );
  };

  linuxRuntimeLibs = [
    alsa-lib
    dbus
    fontconfig
    libGL
    libx11
    libxcb
    libxcursor
    libxext
    libxi
    libxkbcommon
    libxrandr
    openssl
    vulkan-loader
    wayland
  ];

  # Extra shared libraries required by the optional runtime-downloaded CEF browser engine and
  # Office preview engine (matching apps/desktop/scripts/package-linux.sh). Because both engines
  # are downloaded at runtime as FHS glibc executables, stock NixOS needs `programs.nix-ld` with
  # `programs.nix-ld.libraries = pkgs.opencode-desktop.passthru.nixLdLibraries;` to launch them.
  linuxEngineLibs = [
    stdenv.cc.cc.lib
    at-spi2-core
    cairo
    cups
    libdrm
    libgbm
    libxcomposite
    libxdamage
    libxfixes
    nspr
    nss
    pango
  ];
in
rustPlatform.buildRustPackage (finalAttrs: {
  pname = "opencode-desktop";
  inherit (opencode) version;

  src = lib.cleanSource ../packages/desktop;

  cargoLock = {
    lockFile = ../packages/desktop/Cargo.lock;
    outputHashes = cargoOutputHashes;
  };

  cargoBuildFlags = [
    "-p"
    "opencode-desktop"
  ];

  # packages/desktop has no unit/integration tests by repo policy.
  doCheck = false;

  nativeBuildInputs = [
    pkg-config
    makeBinaryWrapper
  ]
  ++ lib.optional stdenv.hostPlatform.isx86_64 nasm
  ++ lib.optionals stdenv.hostPlatform.isLinux [
    copyDesktopItems
    patchelf
  ]
  ++ lib.optionals stdenv.hostPlatform.isDarwin [
    darwin.autoSignDarwinBinariesHook
    # zig's ghostty-vt step shells out to libtool.
    cctools.libtool
    # Ghostty's libsystem_override.sh also needs nmedit. Keep stdenv's ar, nm and ranlib on PATH.
    (linkFarm "ghostty-nmedit" {
      "bin/nmedit" = lib.getExe' cctools "nmedit";
    })
  ];

  buildInputs = [ aws-lc sqlite zstd ] ++ lib.optionals stdenv.hostPlatform.isLinux linuxRuntimeLibs;

  desktopItems = lib.optional stdenv.hostPlatform.isLinux (makeDesktopItem {
    name = "ai.opencode.desktop";
    desktopName = "OpenCode";
    exec = "opencode-desktop %u";
    icon = "ai.opencode.desktop";
    startupWMClass = "ai.opencode.desktop";
    categories = [ "Development" ];
    mimeTypes = [ "x-scheme-handler/opencode" ];
  });

  env = {
    OPENCODE_RUNE_VERSION = finalAttrs.version;
    OPENCODE_RUNE_BUILD_CHANNEL = "stable";
    # Match the bundled CLI's prod channel without moving existing service config or TUI state.
    OPENCODE_RUNE_SERVICE_FILE = "service-prod.json";
    # Use thin LTO + 16 CGUs so local Nix builds don't require fat-LTO's ~10+ GB single-rustc RAM.
    CARGO_PROFILE_RELEASE_LTO = "thin";
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16";
    ZIG = "${zigToolchain}/zig";
  }
  // lib.optionalAttrs (rev != "dirty") {
    OPENCODE_RUNE_COMMIT = rev;
  };

  postPatch = ''
    patchShebangs apps/desktop/scripts scripts
    # nixpkgs' importCargoLock only vendors [[package]] entries, omitting [[patch.unused]].
    # Strip unused [patch.crates-io] git patches listed in Cargo.lock so offline Cargo succeeds.
    awk '
      /^\[\[patch\.unused\]\]/ { in_unused = 1; next }
      /^\[\[/ { in_unused = 0 }
      in_unused && /^name = "/ {
        sub(/^name = "/, ""); sub(/"$/, "");
        print
      }
    ' Cargo.lock | while IFS= read -r pkg; do
      sed -i "/^$pkg = { git = /d" Cargo.toml
    done
  '';

  preBuild = ''
    # importCargoLock flattens git workspace crates to <name>-<version>, so rune-paint/build.rs
    # cannot resolve ../rune-render/src/shaders. Stage the WGSL files inside rune-paint's
    # built-in shaders/ fallback (matching Rune's published .crate layout).
    vendor_dir="''${cargoDepsCopy:-$NIX_BUILD_TOP/cargo-vendor-dir}"
    for paint_dir in "$vendor_dir"/rune-paint-*; do
      if [ -d "$paint_dir" ] && [ ! -f "$paint_dir/shaders/clip.wgsl" ]; then
        tmp_paint="$TMPDIR/$(basename "$paint_dir")"
        cp -RL "$paint_dir" "$tmp_paint"
        chmod -R u+w "$tmp_paint"
        mkdir -p "$tmp_paint/shaders"
        cp "$vendor_dir"/rune-render-*/src/shaders/*.wgsl "$tmp_paint/shaders/"
        rm -rf "$paint_dir"
        mv "$tmp_paint" "$paint_dir"
      fi
    done

    mkdir -p "$TMPDIR/ghostty-src" "$TMPDIR/ghostty-vt-cache/zig-pkg-cache/p"
    tar -xzf ${ghosttyVtTarball} --strip-components=1 -C "$TMPDIR/ghostty-src"
    cp ${ghosttyVtZigCache}/p/*.tar.gz "$TMPDIR/ghostty-vt-cache/zig-pkg-cache/p/"
    chmod -R u+w "$TMPDIR/ghostty-src" "$TMPDIR/ghostty-vt-cache"
    export GHOSTTY_SOURCE_DIR="$TMPDIR/ghostty-src"
    export GHOSTTY_VT_CACHE_DIR="$TMPDIR/ghostty-vt-cache"
  '';

  postInstall =
    lib.optionalString stdenv.hostPlatform.isLinux ''
      for size in 16 22 24 32 48 64 128 256; do
        install -Dm644 "apps/desktop/assets/icon-prod/linux/$size.png" \
          "$out/share/icons/hicolor/''${size}x''${size}/apps/ai.opencode.desktop.png"
      done
      install -Dm644 apps/desktop/assets/icon-prod/art-512.png \
        "$out/share/icons/hicolor/512x512/apps/ai.opencode.desktop.png"

      # Bundled CLI discovered by apps/desktop/src/workspace/servers/sidecar/cli.rs (`find_bundled_cli`).
      install -Dm755 ${lib.getExe opencode} "$out/share/opencode/opencode-cli"
      printf '%s\n' "${opencode.version}" > "$out/share/opencode/opencode-cli.version"

      # Externalized non-English locales emitted by crates/opencode-i18n/build.rs when
      # OPENCODE_RUNE_BUILD_CHANNEL is non-local; bundle.rs resolves <prefix>/share/<exe_name>/i18n
      # against the unwrapped $out/bin/opencode-desktop binary.
      i18n_src="target/${stdenv.hostPlatform.rust.cargoShortTarget}/$cargoBuildType/i18n"
      if [[ ! -d "$i18n_src" ]]; then
        echo "nix/desktop.nix: missing required i18n directory $i18n_src" >&2
        exit 1
      fi
      shopt -s nullglob
      i18n_files=("$i18n_src"/*.txt "$i18n_src"/*.spans)
      shopt -u nullglob
      i18n_txt_stems=()
      i18n_spans_stems=()
      for f in "''${i18n_files[@]}"; do
        [[ -f "$f" ]] || continue
        base="''${f##*/}"
        if [[ "$base" == *.txt ]]; then
          i18n_txt_stems+=("''${base%.txt}")
        else
          i18n_spans_stems+=("''${base%.spans}")
        fi
        install -Dm644 "$f" "$out/share/opencode-desktop/i18n/$base"
      done
      if (( ''${#i18n_txt_stems[@]} == 0 && ''${#i18n_spans_stems[@]} == 0 )); then
        echo "nix/desktop.nix: empty required i18n directory $i18n_src" >&2
        exit 1
      fi
      if (( ''${#i18n_txt_stems[@]} != ''${#i18n_spans_stems[@]} )) \
        || [[ "$(printf '%s\n' "''${i18n_txt_stems[@]}" | LC_ALL=C sort)" != "$(printf '%s\n' "''${i18n_spans_stems[@]}" | LC_ALL=C sort)" ]]; then
        echo "nix/desktop.nix: mismatched i18n locale pairs in $i18n_src (''${#i18n_txt_stems[@]} .txt, ''${#i18n_spans_stems[@]} .spans)" >&2
        exit 1
      fi

      install -Dm644 LICENSE "$out/share/doc/opencode-desktop/LICENSE"
      install -Dm644 THIRD_PARTY_NOTICES.md "$out/share/doc/opencode-desktop/THIRD_PARTY_NOTICES.md"
    ''
    + lib.optionalString stdenv.hostPlatform.isDarwin ''
      app="$out/Applications/OpenCode.app/Contents"
      mkdir -p "$app/MacOS" "$app/Resources"
      mv "$out/bin/opencode-desktop" "$app/MacOS/opencode-desktop"
      makeWrapper "$app/MacOS/opencode-desktop" "$out/bin/opencode-desktop"

      install -Dm644 apps/desktop/assets/icon-prod/icon.icns "$app/Resources/icon.icns"
      install -Dm755 ${lib.getExe opencode} "$app/Resources/opencode-cli"
      printf '%s\n' "${opencode.version}" > "$app/Resources/opencode-cli.version"
      install -Dm644 LICENSE "$app/Resources/LICENSE"
      install -Dm644 THIRD_PARTY_NOTICES.md "$app/Resources/THIRD_PARTY_NOTICES.md"

      cat > "$app/Info.plist" <<EOF
      <?xml version="1.0" encoding="UTF-8"?>
      <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
      <plist version="1.0"><dict>
        <key>CFBundleName</key><string>OpenCode</string>
        <key>CFBundleDisplayName</key><string>OpenCode</string>
        <key>CFBundleIdentifier</key><string>ai.opencode.desktop.nix</string>
        <key>CFBundleExecutable</key><string>opencode-desktop</string>
        <key>CFBundleIconFile</key><string>icon</string>
        <key>CFBundlePackageType</key><string>APPL</string>
        <key>CFBundleShortVersionString</key><string>${finalAttrs.version}</string>
        <key>CFBundleVersion</key><string>1</string>
        <key>LSMinimumSystemVersion</key><string>13.0</string>
        <key>NSHighResolutionCapable</key><true/>
        <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
        <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
        <key>CFBundleURLTypes</key><array><dict>
          <key>CFBundleURLName</key><string>ai.opencode.desktop</string>
          <key>CFBundleURLSchemes</key><array><string>opencode</string></array>
        </dict></array>
        <key>NSLocalNetworkUsageDescription</key><string>OpenCode connects to devices on your local network for SSH servers you add, commands you run in its terminals, and sites you open in the browser pane.</string>
        <key>NSMicrophoneUsageDescription</key><string>OpenCode uses the microphone when you dictate prompts or join voice sessions.</string>
      </dict></plist>
      EOF
    '';

  # Add dlopen runtime libraries (Wayland, libxkbcommon, Vulkan, EGL, X11, fontconfig, D-Bus)
  # directly to DT_RUNPATH after fixupPhase's shrink-rpath so child terminals don't inherit LD_LIBRARY_PATH.
  postFixup = lib.optionalString stdenv.hostPlatform.isLinux ''
    patchelf --add-rpath "${lib.makeLibraryPath linuxRuntimeLibs}" "$out/bin/opencode-desktop"
  '';

  passthru = {
    inherit updaters;
  }
  // lib.optionalAttrs stdenv.hostPlatform.isLinux {
    # Libraries for NixOS `programs.nix-ld.libraries` to support the optional runtime-downloaded
    # browser (CEF) and Office preview sidecar engines.
    nixLdLibraries = linuxRuntimeLibs ++ linuxEngineLibs;
  };

  meta = {
    description = "OpenCode Desktop App";
    longDescription = ''
      Native Rust/Rune OpenCode Desktop application with bundled OpenCode CLI sidecar and
      embedded Ghostty VT terminal. On stock NixOS, the optional runtime-downloaded Chromium/CEF
      browser pane and Office preview engines require `programs.nix-ld.enable = true` with
      `programs.nix-ld.libraries = pkgs.opencode-desktop.passthru.nixLdLibraries`.
    '';
    mainProgram = "opencode-desktop";
    inherit (opencode.meta) homepage license platforms;
  };
})

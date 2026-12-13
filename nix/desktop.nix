{
  lib,
  stdenv,
  stdenvNoCC,
  rustPlatform,
  fetchurl,
  pkg-config,
  nasm,
  xz,
  git,
  cacert,
  patchelf,
  makeBinaryWrapper,
  copyDesktopItems,
  makeDesktopItem,
  darwin,
  alsa-lib,
  at-spi2-core,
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
}:
let
  # Pinned in packages/desktop/crates/terminal/build_support.rs.
  ghosttyCommit = "83fb95624b0439ee660c2679b43b38c8b63769cd";
  ghosttyVersion = "1.4.0-main+83fb956";
  ghosttyVtTarball = fetchurl {
    url = "https://tip.files.ghostty.org/${ghosttyCommit}/libghostty-vt-source.tar.gz";
    hash = "sha256-7Veum5VYHIjyYU6XbB0/FGwC1EOjwmE5IA653m5kXrQ=";
  };

  zigSources = {
    "x86_64-linux" = {
      url = "https://ziglang.org/download/0.17.0/zig-x86_64-linux-0.17.0.tar.xz";
      hash = "sha256-HL6d+fJ+a3jRTMvKQ7ZwOkBO957xxGPekB1/CI1OICY=";
    };
    "aarch64-linux" = {
      url = "https://ziglang.org/download/0.17.0/zig-aarch64-linux-0.17.0.tar.xz";
      hash = "sha256-no0RZh1K471XcCo4MngeI60VHd5XmOFqXM1QP2UjT/g=";
    };
    "aarch64-darwin" = {
      url = "https://ziglang.org/download/0.17.0/zig-aarch64-macos-0.17.0.tar.xz";
      hash = "sha256-tgfpuSNHkKAIEWrlvbccYkO4S5+0KlOp5w/eQcBsU2o=";
    };
  };

  zigArchive = fetchurl (
    zigSources.${stdenv.buildPlatform.system}
      or (throw "Unsupported build platform for zig 0.17.0: ${stdenv.buildPlatform.system}")
  );

  zig017 = stdenvNoCC.mkDerivation {
    pname = "zig";
    version = "0.17.0";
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
  # Zig 0.17.0 writes deterministic tar+gzip archives (mtime=0, mode=0664, sorted POSIX paths).
  ghosttyVtZigCache = stdenvNoCC.mkDerivation {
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

      # Mirror fallback matching crates/terminal/build.rs prefetch_arocc.
      ${zig017}/zig fetch "git+https://github.com/Vexu/arocc#d0c8c4d9c55daa7ef6e40cf0f630a5b5e900989b" || true

      # `--help` runs full `configure` (resolving all eager + lazy dependencies for these flags)
      # and exits cleanly without compiling object files.
      ${zig017}/zig build \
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
    outputHash = "sha256-uLbaDoikmVKYaTaRSqTss2QFd58h1TyeLYO51twy9AE=";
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
    outputHashes = {
      "naga-30.0.1" = "sha256-tofUpKNqVK0MH+gSPLFwQtZ6aWPjYmcJKLptPr7jIDY=";
      "psychoscript-0.8.0" = "sha256-Q+hMdgZ77mO/0xut/t3k3DB2UGg6GwvSInlZ/NQwB0c=";
    };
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
  ];

  buildInputs = [ sqlite zstd ] ++ lib.optionals stdenv.hostPlatform.isLinux linuxRuntimeLibs;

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
    # Use thin LTO + 16 CGUs so local Nix builds don't require fat-LTO's ~10+ GB single-rustc RAM.
    CARGO_PROFILE_RELEASE_LTO = "thin";
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16";
    ZIG = "${zig017}/zig";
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

  passthru = lib.optionalAttrs stdenv.hostPlatform.isLinux {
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

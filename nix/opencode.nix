{
  lib,
  stdenvNoCC,
  stdenv,
  callPackage,
  bun,
  nodejs,
  patchelf,
  sysctl,
  makeBinaryWrapper,
  models-dev,
  ripgrep,
  wayland,
  installShellFiles,
  versionCheckHook,
  writableTmpDirAsHomeHook,
  node_modules ? callPackage ./node_modules.nix { },
}:
stdenvNoCC.mkDerivation (finalAttrs: {
  pname = "opencode";
  inherit (node_modules) version src;
  inherit node_modules;

  nativeBuildInputs = [
    bun
    nodejs # for patchShebangs node_modules
    installShellFiles
    makeBinaryWrapper
    models-dev
    writableTmpDirAsHomeHook
  ] ++ lib.optional stdenvNoCC.hostPlatform.isLinux patchelf;

  postPatch = ''
    # NOTE: Relax Bun version check to be a warning instead of an error
    substituteInPlace packages/script/src/index.ts \
      --replace-fail 'throw new Error(`This script requires bun@''${expectedBunVersionRange}' \
                     'console.warn(`Warning: This script requires bun@''${expectedBunVersionRange}'
  '';

  configurePhase = ''
    runHook preConfigure

    cp -R ${finalAttrs.node_modules}/. .
    patchShebangs node_modules
    patchShebangs packages/*/node_modules

    runHook postConfigure
  '';

  # Patch prebuilt Linux ELF binaries before buildPhase hashes and embeds them,
  # so child processes do not inherit LD_LIBRARY_PATH from the wrapper.
  postConfigure = lib.optionalString stdenvNoCC.hostPlatform.isLinux ''
    mapfile -d $'\0' -t watchers < <(find node_modules -type f -path '*/@parcel/watcher-linux-*-glibc/watcher.node' -print0)
    if [ "''${#watchers[@]}" -eq 0 ]; then
      echo "error: no @parcel/watcher glibc watcher.node found under node_modules" >&2
      exit 1
    fi
    for addon in "''${watchers[@]}"; do
      echo "patching $addon"
      chmod u+w "$addon"
      patchelf --add-rpath "${lib.makeLibraryPath [ stdenv.cc.cc ]}" "$addon"
      ${lib.optionalString (stdenvNoCC.buildPlatform.canExecute stdenvNoCC.hostPlatform) ''
        bun -e 'require(process.argv[1])' "$PWD/$addon"
      ''}
    done

    # OpenTUI dlopens libwayland-client.so.0 for clipboard images.
    mapfile -d $'\0' -t opentui_libs < <(find node_modules -type f -path '*/@opentui/core-linux-*/libopentui.so' ! -path '*/@opentui/core-linux-*-musl/*' -print0)
    if [ "''${#opentui_libs[@]}" -eq 0 ]; then
      echo "error: no @opentui/core glibc libopentui.so found under node_modules" >&2
      exit 1
    fi
    for so in "''${opentui_libs[@]}"; do
      echo "patching $so"
      chmod u+w "$so"
      patchelf --add-rpath "${lib.makeLibraryPath [ wayland ]}" "$so"
    done

    # Skip missing or statically linked opencode-pty binaries (e.g. static musl).
    while IFS= read -r -d $'\0' bin; do
      if patchelf --print-interpreter "$bin" >/dev/null 2>&1; then
        echo "patching $bin"
        chmod u+w "$bin"
        patchelf \
          --set-interpreter "${stdenv.cc.bintools.dynamicLinker}" \
          --set-rpath "${lib.makeLibraryPath [ stdenv.cc.libc ]}" \
          "$bin"
      fi
    done < <(find node_modules -type f -path '*/@opencode/pty-linux-*-gnu/bin/opencode-pty' -print0)
  '';

  env.MODELS_DEV_API_JSON = "${models-dev}/dist/_api.json";
  env.OPENCODE_DISABLE_MODELS_FETCH = true;
  env.OPENCODE_VERSION = finalAttrs.version;
  env.OPENCODE_CHANNEL = "prod";
  env.NODE_OPTIONS = "--max-old-space-size=4096";

  buildPhase = ''
    runHook preBuild

    cd ./packages/cli
    # Headless CLI build until a dedicated Nix derivation builds packages/desktop/apps/web.
    bun --bun ./script/build.ts --single --skip-install --skip-ripgrep --skip-web-ui

    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall

    install -Dm755 dist/cli-*/bin/opencode $out/bin/opencode

    wrapProgram $out/bin/opencode \
      --set OPENCODE_DISABLE_AUTOUPDATE true \
      --prefix PATH : ${
        lib.makeBinPath (
          [
            ripgrep
          ]
          # bun runs sysctl to detect if running on rosetta2
          ++ lib.optional stdenvNoCC.hostPlatform.isDarwin sysctl
        )
      }

    ln -s opencode $out/bin/opencode2

    runHook postInstall
  '';

  postInstall = lib.optionalString (stdenvNoCC.buildPlatform.canExecute stdenvNoCC.hostPlatform) ''
    # v2 dropped the `completion` subcommand; --completions is the global flag.
    # --completions also accepts sh, which emits the same script as bash.
    # staged to files, substitute below rejects anything that is not a regular file
    $out/bin/opencode --completions bash > opencode.bash
    $out/bin/opencode --completions zsh > _opencode
    $out/bin/opencode --completions fish > opencode.fish

    installShellCompletion --cmd opencode \
      --bash opencode.bash \
      --fish opencode.fish \
      --zsh _opencode

    # OPENCODE_CLI_NAME is a build-time define, so the opencode2 copies are
    # renamed rather than regenerated. --replace-fail is a global literal
    # substitution, so any lowercase opencode that later appears in a
    # description or help text ships as opencode2 in the opencode2 copy.
    substitute opencode.bash opencode2.bash --replace-fail opencode opencode2
    substitute _opencode _opencode2 --replace-fail opencode opencode2
    substitute opencode.fish opencode2.fish --replace-fail opencode opencode2

    installShellCompletion --cmd opencode2 \
      --bash opencode2.bash \
      --fish opencode2.fish \
      --zsh _opencode2
  '';

  nativeInstallCheckInputs = [
    versionCheckHook
    writableTmpDirAsHomeHook
  ];
  doInstallCheck = true;
  versionCheckKeepEnvironment = [ "HOME" "OPENCODE_DISABLE_MODELS_FETCH" ];
  versionCheckProgramArg = "--version";

  passthru = {
    env = finalAttrs.env;
  };

  meta = {
    description = "The open source coding agent";
    homepage = "https://opencode.ai";
    license = lib.licenses.mit;
    mainProgram = "opencode";
    inherit (node_modules.meta) platforms;
  };
})

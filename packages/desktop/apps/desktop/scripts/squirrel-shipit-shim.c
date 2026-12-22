// Clean-room macOS cutover shims for OpenCode (Rune):
//
// 1. `-DSQUIRREL_FRAMEWORK_STUB`:
//    Minimal dynamic library stub for `Contents/Frameworks/Squirrel.framework/Versions/A/Squirrel`.
//
// 2. `-DLEGACY_MACOS_EXE_TRAMPOLINE -DOPENCODE_LEGACY_TRAMPOLINE_TARGET="\"OpenCode Dev\""`:
//    Signed regular-file Mach-O exec trampoline at `Contents/MacOS/opencode-desktop` for dev-channel
//    installs migrating off Rune builds that shipped `CFBundleExecutable = opencode-desktop` (e.g.
//    0.0.0-dev-1450). Pinned `rune-update` inspects `staged_app.join(&self.exe_rel)` as a regular
//    non-symlink file and spawns it with `--apply-update ... --exe-rel Contents/MacOS/opencode-desktop`.
//    This trampoline resolves its own canonical enclosing `.app` bundle, rewrites only the legacy
//    `--exe-rel Contents/MacOS/opencode-desktop` flag before `--` when `argv[1] == "--apply-update"`,
//    and `execv`s the sibling `Contents/MacOS/<target>` binary preserving PID, env, and fds.
//
// 3. Default (no macro): `Squirrel.framework/Versions/A/Resources/ShipIt` relaunch shim for macOS 11+.
//    During Electron -> Rune auto-update, Squirrel.Mac spawns `Squirrel.framework/Resources/ShipIt`
//    with `argv = [shipit_path, "___launch___", "file:///path/to/App.app"]`.
//    Security model:
//    - Ignores `argv[2]` completely (never opens an attacker-supplied path or URL).
//    - Acts only when `argc >= 2 && strcmp(argv[1], "___launch___") == 0`; exits 0 otherwise.
//    - Resolves its own canonical path via `_NSGetExecutablePath` + `realpath`, verifies the exact
//      suffix `/Contents/Frameworks/Squirrel.framework/Versions/A/Resources/ShipIt` inside a valid
//      `.app` bundle, and launches that enclosing bundle via `/usr/bin/open`.

#ifdef SQUIRREL_FRAMEWORK_STUB
__attribute__((visibility("default"))) int opencode_squirrel_bridge_stub(void);
__attribute__((visibility("default"))) int opencode_squirrel_bridge_stub(void) {
    return 0;
}
#elif defined(LEGACY_MACOS_EXE_TRAMPOLINE)
#ifndef OPENCODE_LEGACY_TRAMPOLINE_TARGET
#error "Define OPENCODE_LEGACY_TRAMPOLINE_TARGET to the sibling CFBundleExecutable name"
#endif
#include <limits.h>
#include <mach-o/dyld.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int is_apply_value_flag(const char *flag) {
    return strcmp(flag, "--wait") == 0 ||
           strcmp(flag, "--dest") == 0 ||
           strcmp(flag, "--staged") == 0 ||
           strcmp(flag, "--ready-dir") == 0 ||
           strcmp(flag, "--version") == 0 ||
           strcmp(flag, "--sha256") == 0 ||
           strcmp(flag, "--updates") == 0;
}

int main(int argc, char **argv) {
    static const char kSelfSuffix[] = "/Contents/MacOS/opencode-desktop";
    static const char kMacOsDir[] = "/Contents/MacOS/";
    static const char kLegacyExeRel[] = "Contents/MacOS/opencode-desktop";
    static const char kAppExt[] = ".app";
    static const char kTargetName[] = OPENCODE_LEGACY_TRAMPOLINE_TARGET;
    static char kNewExeRel[] = "Contents/MacOS/" OPENCODE_LEGACY_TRAMPOLINE_TARGET;

    char exec_buf[PATH_MAX * 2];
    uint32_t exec_size = (uint32_t)sizeof(exec_buf);
    if (_NSGetExecutablePath(exec_buf, &exec_size) != 0) {
        return 1;
    }

    char resolved[PATH_MAX];
    if (realpath(exec_buf, resolved) == NULL) {
        return 1;
    }

    size_t len = strlen(resolved);
    size_t suffix_len = sizeof(kSelfSuffix) - 1;
    size_t ext_len = sizeof(kAppExt) - 1;
    if (len <= suffix_len + ext_len) {
        return 1;
    }
    if (memcmp(resolved + (len - suffix_len), kSelfSuffix, suffix_len) != 0) {
        return 1;
    }

    size_t app_len = len - suffix_len;
    if (resolved[0] != '/' ||
        memcmp(resolved + (app_len - ext_len), kAppExt, ext_len) != 0 ||
        resolved[app_len - ext_len - 1] == '/') {
        return 1;
    }

    size_t dir_len = sizeof(kMacOsDir) - 1;
    size_t target_len = sizeof(kTargetName) - 1;
    if (target_len == 0 || memchr(kTargetName, '/', target_len) != NULL) {
        return 1;
    }

    char target_path[PATH_MAX];
    if (app_len + dir_len + target_len + 1 > sizeof(target_path)) {
        return 1;
    }
    memcpy(target_path, resolved, app_len);
    memcpy(target_path + app_len, kMacOsDir, dir_len);
    memcpy(target_path + app_len + dir_len, kTargetName, target_len + 1);

    size_t n_args = argc > 0 ? (size_t)argc : 1;
    char **new_argv = (char **)calloc(n_args + 1, sizeof(char *));
    if (new_argv == NULL) {
        return 1;
    }
    new_argv[0] = target_path;
    for (int i = 1; i < argc; i++) {
        new_argv[i] = argv[i];
    }
    if (argc >= 2 && strcmp(argv[1], "--apply-update") == 0) {
        for (int i = 2; i < argc; i++) {
            if (strcmp(argv[i], "--") == 0) {
                break;
            }
            if (strcmp(argv[i], "--exe-rel") == 0 && i + 1 < argc) {
                if (strcmp(argv[i + 1], kLegacyExeRel) == 0) {
                    new_argv[i + 1] = kNewExeRel;
                }
                i++;
            } else if (is_apply_value_flag(argv[i]) && i + 1 < argc) {
                i++;
            }
        }
    }

    execv(target_path, new_argv);
    free(new_argv);
    return 1;
}
#else
#include <limits.h>
#include <mach-o/dyld.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv) {
    static const char kSuffix[] =
        "/Contents/Frameworks/Squirrel.framework/Versions/A/Resources/ShipIt";
    static const char kAppExt[] = ".app";
    static char kOpenBin[] = "/usr/bin/open";

    if (argc < 2 || strcmp(argv[1], "___launch___") != 0) {
        return 0;
    }

    char exec_buf[PATH_MAX * 2];
    uint32_t exec_size = (uint32_t)sizeof(exec_buf);
    if (_NSGetExecutablePath(exec_buf, &exec_size) != 0) {
        return 1;
    }

    char resolved[PATH_MAX];
    if (realpath(exec_buf, resolved) == NULL) {
        return 1;
    }

    size_t len = strlen(resolved);
    size_t suffix_len = sizeof(kSuffix) - 1;
    size_t ext_len = sizeof(kAppExt) - 1;
    if (len <= suffix_len + ext_len) {
        return 1;
    }
    if (memcmp(resolved + (len - suffix_len), kSuffix, suffix_len) != 0) {
        return 1;
    }

    size_t app_len = len - suffix_len;
    resolved[app_len] = '\0';
    if (resolved[0] != '/' ||
        memcmp(resolved + (app_len - ext_len), kAppExt, ext_len) != 0 ||
        resolved[app_len - ext_len - 1] == '/') {
        return 1;
    }

    char *const open_argv[] = { kOpenBin, resolved, NULL };
    execv(kOpenBin, open_argv);
    return 1;
}
#endif

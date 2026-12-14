// Clean-room Squirrel.Mac -> OpenCode (Rune) relaunch bridge for macOS 11+.
//
// During the one-time Electron -> Rune auto-update cutover on macOS, Electron's
// Squirrel.Mac updater swaps the new bundle into place and relaunches it by
// spawning `<App>.app/Contents/Frameworks/Squirrel.framework/Resources/ShipIt`
// with `argv = [shipit_path, "___launch___", "file:///path/to/App.app"]`.
//
// Security model:
// - Ignores `argv[2]` completely (never opens an attacker-supplied path or URL).
// - Acts only when `argc >= 2 && strcmp(argv[1], "___launch___") == 0`; exits 0 otherwise.
// - Resolves its own canonical path via `_NSGetExecutablePath` + `realpath`,
//   verifies the exact suffix `/Contents/Frameworks/Squirrel.framework/Versions/A/Resources/ShipIt`
//   inside a valid `.app` bundle, and launches that enclosing bundle via `/usr/bin/open`.

#ifdef SQUIRREL_FRAMEWORK_STUB
__attribute__((visibility("default"))) int opencode_squirrel_bridge_stub(void);
__attribute__((visibility("default"))) int opencode_squirrel_bridge_stub(void) {
    return 0;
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

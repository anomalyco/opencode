// Delegates session JSON export to Desktop's native `session.export` command so fetching,
// adaptive page-size shrinking, pretty-printing, and saving run off the UI thread and outside
// the 64 MiB / 250 ms plugin VM (including for subagent sessions).

function startExport(env, sid) {
    if (!sid) return;
    env.Commands.Run("session.export", sid);
}

module.exports = { startExport };

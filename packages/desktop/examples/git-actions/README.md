# Git actions for OpenCode Desktop

Use a Desktop build from this fork that supports `Models.List(true)`.

1. Copy `plugin/` to `~/.config/opencode/plugins/git-actions/` on the machine that runs Desktop.
2. Copy the three Markdown files from `commands/` to `~/.config/opencode/commands/` on each OpenCode server where you want to use them.
3. Open Desktop and enable **Git actions** when prompted.
4. Open a session on the server you want to configure. In **Settings → Preferences → Git actions**, choose a model enabled in **Settings → Models**.

**Commit**, **Push**, and **Create PR** run in the open session. Each action switches the session to the model saved for that server. Choose **Use composer model** to use the current composer selection.

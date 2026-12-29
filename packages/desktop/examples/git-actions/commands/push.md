---
description: Push the current branch to its configured upstream
---

Push the current branch in this session's repository once. Follow its `AGENTS.md` and push rules.

- Check the current branch, configured upstream, and outgoing commits. Stop if there is no repository or upstream, HEAD is detached, the upstream is not the same branch name, or publication would include secrets or unrelated work.
- Push only that branch to that upstream. Use an explicit remote and branch ref. Do not use force, change upstream tracking, push tags, commit changes, or open a pull request.
- Report the remote and branch and whether the push succeeded. If it was rejected, report why and stop.

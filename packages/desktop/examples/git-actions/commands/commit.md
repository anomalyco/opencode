---
description: Commit the staged changes in this project
---

Create one Git commit in this session's repository. Follow its `AGENTS.md` and commit rules.

- Check the current branch, Git status, and staged diff. If there is no repository, the branch is detached, a merge or rebase is in progress, or nothing is staged, report what needs attention and stop.
- Use only the staged changes. Do not stage other files. Stop if the staged changes contain secrets, unrelated work, or changes you cannot verify.
- Write a commit message that describes the staged change. Run the repository's required checks and hooks. Do not bypass them or amend an existing commit.
- Report the commit hash and subject, or the reason no commit was created. Do not push or open a pull request.

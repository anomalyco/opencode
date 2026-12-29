---
description: Open a draft pull request for the current pushed branch
---

Open one draft pull request for the current branch in this session's repository. Follow its `AGENTS.md` and pull request rules.

- Check that the current branch is named, already pushed to its configured upstream, and has no local-only commits. Stop if you cannot identify the head repository and branch unambiguously.
- Use the repository's documented base branch, or its default branch if none is documented. Check for an existing open pull request and return its URL if one exists. If the branch has no changes against the base, stop.
- Summarize the branch diff in the title and description. Use `gh pr create --draft` with an explicit repository, base, and head. Do not commit, push, switch branches, merge, or mark it ready.
- Report the pull request URL, or the reason no pull request was created.

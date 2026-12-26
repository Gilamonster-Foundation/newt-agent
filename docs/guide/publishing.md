# Publishing to GitHub

Start an interactive Newt session with `newt --prompt-for-permissions code .`
in the checkout or its parent workspace. Newt publishes commits. Check for
staged, unstaged and untracked work before deciding what belongs in the PR.

## Find issues in a repository

Use a milestone filter to include older issues beyond the first page of
unfiltered results. Ask for the fields you need to keep the response small.

```sh
gh issue list --milestone v0.9.0 --state open --limit 100 --json number,title
gh issue list --search '0.9.0 in:title' --state open
gh search issues 'table border' --repo owner/repo --state open
```

Newt uses the checkout's origin when you omit `--repo`. Searches cover one
repository and accept plain terms and `in:title,body,comments` field filters.
Select a different repository with `--repo`. Each request accepts a limit of
1 through 100. Newt checks the selected host and its API before running the
read. A network grant alone cannot enable other commands.

Use `gh issue view 7` for a single issue. For several unrelated issues,
request one view per issue. For a release, the milestone filter reads the
matching issues in one call.

## Review a personal GitHub read

In a governed session, run each read on its own. Newt asks before sharing the
result with the model. The prompt shows the GitHub.com host and arguments.
An existing network grant still requires this decision.

```sh
gh auth status
gh api notifications
gh search issues --involves @me --repo owner/repo
gh search prs --mentions @me
```

Authentication status returns only whether GitHub.com authentication was
confirmed. Personal issue filters include `--involves`, `--mentions`,
`--author` and `--assignee`. Supply `--repo owner/repo` to restrict a
personal search to one repository. For another verb or API endpoint, ask
the operator to share the relevant output.

## Give Newt the assignment

> Check the current branch against the live origin and look for open, closed
> and merged PRs. Show me the uncommitted work and the new commits. If the
> work is already merged, stop. Otherwise check the push with a dry run,
> request approval to push the exact commit, then request a draft PR.

Use a separate `run_command` for each step. From a parent workspace, set
`cwd` to the checkout for every call, as in
`{"cwd":"my-repo","command":"git fetch origin --prune"}`. For a branch
named `feature/example` with a default branch of `main`, Newt can run these
checks.

```sh
git status --short --branch
git fetch origin --prune
gh pr list --head feature/example --state all --json number,state,title,url
git merge-base origin/main HEAD
git log --oneline origin/main..HEAD
git push --dry-run origin
```

A missing remote branch can mean that GitHub deleted it after a merge.
Compare the actual changes when a squash merge or history rewrite makes the
commit IDs differ. If there is no merge base, investigate before treating the
commit list as new work. A closed PR alone does not establish a merge.

For a short result, Newt also understands this form.

```sh
git push --dry-run origin 2>&1 | tail -20; echo "EXIT:${PIPESTATUS[0]}"
```

Newt interprets `head`, `tail` and the status display locally. In a pipeline,
`${PIPESTATUS[0]}` reports the Git result and `$?` reports the line filter's
result. Newt records the Git result even when the filter succeeds. Put other
commands in separate calls. Set the working directory with `cwd` or a leading
`cd directory &&`.

## Review each publication

The publication prompts start on **Deny**. Press **y** and **Enter** to
allow once. Press **Enter** without changing the selection to decline.

1. For `git push origin`, approve the destination and the local **Build**
   request if needed. Build lets the repository run its pre-push checks
   offline. After those checks pass, review the repository, branch and exact
   commit. When Newt already has permission to run `gh` and contact both
   `github.com` and `api.github.com`, the prompt also shows recent PRs for
   that branch in the same repository. Check whether a merged PR had the
   same head commit. If the history is unavailable or unexpected, decline
   and investigate first. **Allow once** publishes the selected commit.
2. For `gh pr create --draft --title 'Describe the change' --body 'What changed and how it was tested'`,
   review the repository, head, base, draft status, title and body. **Allow
   once** sends this request. Newt derives the base from `origin/HEAD`.
3. Check the returned PR URL. If a response is lost, repeat the PR lookup
   before trying again.

The interactive terminal asks for each push and PR even with a saved GitHub
network grant. Denying or cancelling either stops that action. Declining the
PR leaves an already pushed branch on the remote. A dry run still runs the
hook and checks remote access, but creates no remote branch. Headless
sessions keep their existing capability policy.

## Assign a milestone to several issues

Ask Newt to name the issues and the exact open milestone in the task
repository. For example, from the workspace root or its active task worktree,
Newt can request one review with the following command.

```sh
gh issue edit 7 11 19 --milestone 'Release 9'
```

Check the repository, the number of changes and every **Current → Proposed**
entry, especially issues moving from a different release. Use **Page Down**
and **Page Up** to read a long list. **Allow once** covers just this list.
A saved GitHub network grant still requires this review. Issues
already assigned to the target are skipped. If all match, no approval or
write is needed.

Newt rechecks the target and affected assignments before writing. GitHub
applies each update separately. If a write cannot be confirmed, Newt stops
and lists confirmed changes, the uncertain issue and any issues left to
attempt. Check the uncertain issue on GitHub before retrying.

Specify up to 100 distinct issue numbers. You can use a backslash at the
end of a line between arguments to continue the same command. The optional
`--repo` must match the GitHub origin. Pull requests, other fields, shell
loops and raw API writes are outside this operation.

## Remove a remote branch after a merge

First review the PR and confirm nobody still needs the branch. In an
interactive session, ask Newt to remove only the remote copy of the
checked-out feature branch and verify the result. For example, from the
checkout of `feature/example`, the agent can use either spelling.

```sh
git push origin --delete feature/example
git push --delete origin feature/example
```

Run just one of these commands. Newt runs the repository's pre-push hook
offline and checks the live branch on GitHub. The **Delete this remote
branch** prompt names the repository, full ref and commit. It starts on
**Deny**, even with a saved network grant. **Allow once** removes this one
remote branch for everyone. Newt checks that it disappeared. The local
branch, worktree and remote-tracking refs are left alone.

Deletion requires an interactive operator, a non-default branch on
`origin`, a matching remote tip and Git with `hook run --to-stdin` support.
If someone updates the remote during approval, Newt refuses to remove the
new tip. If the result is uncertain, check the remote before retrying.
Avoid chaining a second command for verification. Newt performs the check
itself. Raw GitHub API calls, arbitrary refspecs, force flags and multi-ref
deletions remain unavailable.

## Resolve a refusal

- **Fetch over SSH** — Use a standalone `git fetch origin --prune`. A
  compound shell command can fall back to a worker where SSH is disabled.
  The standalone fetch needs write access to the repository's Git metadata.
- **Private PR lookup** — Approve only the requested GitHub destinations.
  Newt can use the active github.com login from the host's `gh` credential
  store. Keep credentials out of chat and the checkout.
- **Linked worktree** — If the Build worker cannot read the common Git
  directory, restart Newt in the linked worktree or use the task worktree
  created in this session.
- **macOS** — Publishing an existing commit uses Git's `hook run` with
  `--to-stdin` inside the Build worker. Use a Git version that supports this
  option. Creating a new native commit still requires the
  [authenticated commit broker](../design/agent-toolchain.md#native-commit-adapter-scoped-implementation).
  Review and commit any remaining work in your own terminal before asking
  Newt to publish it.

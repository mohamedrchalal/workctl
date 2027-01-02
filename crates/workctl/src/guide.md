# Working here with workctl

Already on a task, or not sure? Run `workctl next` in its folder.

Several agents may work in this repository at the same time, started by different tools. workctl keeps the list of tasks, gives each task a folder of its own, and publishes finished work to `{target}` after a review.

**Take a task before you change a file. Edit only in the folder of that task.**

Choose a name for yourself that no other agent uses, such as `claude-1`. Commands that act on a claim or a review want it as `--agent`.

## Do a task

1. **Find it.** `workctl ready` lists the tasks that you can take. If what the user asked for is not there, add it. Split a big job into tasks that change different files, so that others can help:

   ```sh
   workctl add CART-1 --segment cart --title "Round totals" --scope "src/cart/**,tests/cart/**"
   ```

   `--scope` lists every file that the task may change. `--segment` is a short name for that part of the project. Add `--depends CART-0` if another task has to be done first, and `--hotspot` only if the task has to change a protected file. `workctl config` lists those.

2. **Claim it.** This makes the folder and prints its path, and your claim identity. The identity is shown once, so remember it. Do not write it into the folder.

   ```sh
   workctl claim CART-1 --agent claude-1
   ```

3. **Work in that folder** and commit there. Every command from here on needs the identity:

   ```sh
   WORKCTL_CLAIM=<IDENTITY> git commit -m "Round totals"
   ```

   PowerShell does not know that form. There, run `$env:WORKCTL_CLAIM = "<IDENTITY>"` first and then `git commit` alone. {commits}

4. **Keep it.** The claim ends after {minutes} minutes unless you renew it. Do that about every {renew} minutes:

   ```sh
   workctl heartbeat CART-1 --agent claude-1 --claim <IDENTITY>
   ```

5. **Hand it over** when everything is committed. Say what you did, what you tested and what is still open:

   ```sh
   workctl finish CART-1 --agent claude-1 --claim <IDENTITY> --summary "Rounds half up. Tests added."
   ```

   Commit nothing to the task after that. If you have a question for the user, begin the summary with `Question: `.

## Review a task

Another agent should review, not the one that did the work. If there is none, tell the user that the task waits for a review. `workctl summary` shows what waits for a review. Work in the folder of the task, which `workctl context CART-1` names:

```sh
workctl integrate claim CART-1 --agent codex-1            # prints your review identity, once
git diff {target_word}...HEAD                             # in the folder of the task
workctl integrate verify CART-1 --agent codex-1 --review <IDENTITY>
workctl integrate publish CART-1 --agent codex-1 --review <IDENTITY>
```

Read the change before you verify it. `verify` compares the changed files with the scope and runs the checks of this project:

{checks}

`publish` moves the local branch `{target}` to the commit that passed. It pushes nothing. The folder of the task stays until somebody runs `workctl gc-worktrees --apply`, which removes the folders of published tasks and keeps any that still holds something. Without `--apply` it only lists them.

- **The work is not good enough:** `workctl integrate release CART-1 --agent codex-1 --review <IDENTITY>`, then `workctl reopen CART-1 --reason "<WHAT TO CHANGE>"`. The next claim goes on from there.
- **`integrate claim` says that the candidate does not contain the current target:** others published in the meantime. Merge the two without moving the task's branch, and claim the review of the result:

  ```sh
  git switch --detach task/cart-1
  git merge {target_word}    # resolve conflicts and commit
  workctl integrate claim CART-1 --agent codex-1 --candidate HEAD
  ```

  This result is what gets published, so read the change again. Verify and publish as above, then run `git switch task/cart-1`.

## When something is in the way

- **You need an answer to go on.** Run `workctl block CART-1 --agent ada --reason "Question: Which currency?"` with your claim identity. Stop writing. Your edits stay in the folder and others can claim overlapping files. After `workctl reopen CART-1 --reason "Use euros"`, run `workctl recover CART-1` to read the answer and see how to continue. `workctl context CART-1` shows the history.
- **A command refuses.** Read the message. It says what is wrong and what to do. Do not go around it with plain Git: no commit to `{target}`, no `git commit --no-verify`, no deleted worktree.
- **An agent stopped halfway.** `workctl recover CART-1` shows what it left behind and changes nothing. Ask the user before you take the work over with `--resume`.

These are for the user to decide. Ask first, and say what it would mean:

- which commands may run as checks: `workctl trust --accept`, `workctl init --check`
- going on in spite of a refusal: every option that begins with `--allow-`, and `--adopt-branch`, `--force` and `--include-ignored`
- `workctl mark-done`, and pushing `{target}`
- reopening a task that waits for the user's answer

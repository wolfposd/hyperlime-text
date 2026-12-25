# Intermittent hang of a test on Windows: plan

> Status: not started · 2026-12-25

## What happened

In CI run
[51608821925](https://github.com/wolfposd/hyperlime-text/actions/runs/51608821925)
(commit `11cc861`, 2026-12-24) the `check (windows-latest)` job was stopped by
GitHub after 6 hours. Every other test of the `hyperlime` binary finished
within about 20 seconds; this one never did:

    shell::side_panels::tests::the_chat_transcript_sits_above_a_four_line_input

The commit before it (`3f0b64b`), which differs only in version numbers,
passed on Windows. So the hang is intermittent.

CI jobs now stop after 20 minutes. That limits the cost; it fixes nothing.

## What we know

- 300 runs of `side_panels::tests` on macOS: no hang, slowest run 1.4 s.
- The cause is **not known**. No stack trace of the hang exists.
- The highlight worker's queries all have timeouts.
- Suspect, unproven: the sidebar's folder watcher. The test opens a folder, so
  `Shell::rebuild_tree` calls `FolderWatch::new`
  (`crates/hyperlime/src/folder_watch.rs`), which calls `notify`'s `watch()`.
  On Windows (`notify` 8.2.1, `src/windows.rs`, `send_action_require_ack`) that
  waits for the watcher thread's answer with no time limit. It is the only
  unlimited wait found in the test's path, but reading the code showed no clear
  way for it to get stuck.
- If it is the watcher, the app could freeze the same way when it opens a
  folder on Windows, because the call runs on the UI thread.

## Steps

1. **Reproduce.** On a temporary branch, add a `workflow_dispatch` or
   branch-push workflow for `windows-latest` that builds the test binary once
   and then runs it in a loop, with a limit per run (60 s) and for the job.
   Run the whole binary, not only this test: the hang happened with many tests
   in parallel. Restrict the workflow to that branch.
2. **Record the stacks.** When a run exceeds its limit, dump the stacks of all
   threads before killing it (for example `cdb -p PID -c "~*k; q"` or a
   `procdump -ma` dump uploaded as an artifact, with the `.pdb`).
3. **Fix what the stacks show.**
   - The watcher: start it on a background thread and hand it to the shell
     when ready, so a stuck watcher costs live sidebar updates and not the
     window. The sidebar must re-read its folders once the watch is up, to
     catch changes made in between. Report it to `notify` if the bug is there.
   - Something else: fix it there, and leave the watcher alone.
4. **Verify.** Run the same loop with the fix, for at least several times as
   many runs as it took to reproduce the hang. Then delete the branch and its
   workflow.

If the loop does not reproduce it in a few hundred runs, keep the 20 minute
limit, and have CI dump the stacks when the Windows tests take too long, so
the next hang explains itself.

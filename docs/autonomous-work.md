# Assigning, pausing and recovering work

[中文](autonomous-work.zh-CN.md) · [Home](../README.md) · [Offline checks](storage-preflight.zh-CN.md) · [Backups](recovery.zh-CN.md)

## Give the team a task

Connect a trusted project, assign a Leader and configure the team’s hosts and accounts. In `mpa`, try “Fix the sign-in countdown in the login project. Keep the existing format working and add regression tests.” Implementation and tests belong to one goal. Ask for separate deliveries when two groups should each produce their own version. For discussion only, say so. Use the existing order ID when requesting progress or rework.

The Manager dispatches tasks within their authority. Otherwise the Secretary contacts the Leader directly. A temporarily offline dispatcher retains the assignment. You can address the Leader or specify an existing member. Assigning work leaves appointments intact. For personnel or permission changes, check who proposed the change, who forwarded it and exactly what would change.

To restrict edits, name the allowed project-relative paths explicitly, for example “Only edit `src/export.rs`.” Quote paths containing spaces. Project permissions, your instructions and the parent order all constrain a delegated task. Review any proposed scope change before allowing edits elsewhere. Mentioning a file as a clue for the investigation leaves the rest of the scope intact.

If two projects need the same person, try “Please move the next independent task in project b ahead so another member can start.” A ready alternative can move within b without a separate approval. Running work, priority and membership stay the same. Ask to see options or review the move first if you prefer. “Keep the current queue in project b unchanged” preserves that project’s schedule.

When one team depends on another, include the checkpoint in the request. For example, “Please assign export to project delta. After acceptance, please assign import to project omega.” Submission leaves the second item waiting. Acceptance releases it if both projects are active and the original authority still applies. You can close Home in the meantime. If an item needs attention, check its receipt before resending the request.

To review work before dispatch, include “Send it to me for my approval first.” To save a draft, ask to register the goal without starting work. While the Manager is working, use `Ctrl+O` to inspect progress, keep the consultation running in the background or stop it. On a review card, check the proposed effects before approving the current revision. Changes require a fresh review.

You can keep chatting after dispatch. The Leader inspects the project, plans the work and defines the checks and write scope. Members can hold a technical meeting or request independent verification. A read-only assignment remains read-only. Writes stay within the permitted area of an isolated workspace.

| Record | Meaning | What you can do |
| --- | --- | --- |
| Handoff | Your request reached a dispatcher | If the outcome is unknown, check the original receipt before retrying |
| Dispatch | The root order is on the board | Open `/tasks` for the owner and any blockers |
| Claim | A member holds the current attempt | Inspect host status, checkpoints and child orders |
| Submission | The Leader submitted a version with evidence | Read the report, accept or request changes on the same order |
| Acceptance | You accepted this version | Review each [delivery destination](delivery.zh-CN.md) separately |

When Home shows work awaiting review, press **F6**. Select a project and order if several are ready. For versioned work, check the changes, tests and independent verification. Press **Y** to accept only, **R** for rework and other actions, or **Esc** to decide later. Where available, **D** accepts the version and prepares a directory delivery for separate approval before any write. Other orders open the project’s decision view.

To request changes, describe the revision on the original order. If the work page stays open after you send the request, close any dialog and press **Esc** to return to Home. When the team submits again, the old version is marked as replaced. Check the order ID and the new submission version before accepting.

Home shows one report per submission. If a model is unavailable, the local receipt preserves the evidence. After acceptance, the notification shows the new status. Open `/tasks` and select the order to inspect its history. A team waiting on subtasks needs no reply from you.

When a report shows `/answer`, open it from Home. Check the project, order ID and current question. Select by number or press **E** to enter your own answer. Press **Enter** to send the selection, or **Esc** to leave it unanswered. A recommendation never selects itself. Your answer returns the same order to the queue under its existing permissions. If another device answered first, reopen the latest question. Replies proposed by a model still require review.

Type `/exit` and press Enter or choose it in the command menu. Ctrl+C and Q in browse mode also close Home. Eligible work continues. Reopen with `mpa` to see reports and questions. Language selection uses `--lang`, then `MPA_LANG`, the language saved on normal exit and finally the system locale. Non-interactive commands leave preferences untouched.

### Check an uncertain workbench request

If the connection drops after you let the model interpret a draft, keep the text unchanged in the same project workbench. When prompted, press **Enter** to check the receipt. The workbench looks up the original request ID and project instance even if another terminal has disabled the model. Checking the receipt does not resend the draft.

If the service confirms the request never arrived, it closes the old ID. Review your draft before granting permission again. If the result is still unknown, keep the request ID and avoid submitting the same task again. You can still inspect the team locally with `/staff`.

## Scope and holds

```sh
mpa -p app task "Find the unit used by the timer" --read-only
mpa -p app task "Fix the timer and add tests" --write src,tests --hold
mpa -p app status
mpa -p app release WO-REPLACE
mpa -p app hold WO-REPLACE
mpa -p app stop
mpa -p app start
```

Use the ID from the receipt. `--hold` defers one new order. To pause an existing order, name it in Home, open its actions in the project panel, or run `mpa hold ID`. This blocks new claims on that order and its subtasks. Work already claimed can finish, and other orders in the project can continue. `mpa release ID` lifts only this hold. It preserves pending approvals and any project stop.

`stop` pauses new project claims while existing work can finish. `start` lifts the project pause. Individual holds, drafts, historical safeguards and dependencies stay in force. Resolve missing appointments, unavailable hosts, dependencies and verifier conflicts on the affected order.

The schedule treats a paused project or held order as a normal wait. Only you can lift the corresponding hold. To request changes, select the original submitted order. The team resumes on that order and the earlier report no longer asks for acceptance.

## Upgrades

1. Use the original binaries to drain the daemon and verify a complete private backup. Preserve the original binaries, plugins and backup digest. Keep the old and new instances from running against the same accounts at the same time.
2. With all services offline, set `AGENT_CHANNEL_STATE_DIR`, `MPA_DATA_DIR` and `AGENT_MEMORY_DIR` to the original state, data and memory directories. Run the new program’s read-only check. Verify all three paths and review `dispatch_inventory` by project instance.

   ```sh
   agent-channel --state-dir "${AGENT_CHANNEL_STATE_DIR:?}" storage-check --data-dir "${MPA_DATA_DIR:?}" --memory-dir "${AGENT_MEMORY_DIR:?}"
   ```

3. Rehearse a [restore](recovery.zh-CN.md#还原隔离副本) to a separate directory. The new `mpa doctor --restore` migrates the copy automatically. Inspect `mpa doctor --restore-status DIR`. After an interruption, repeat the original restore command. Keep the `isolated` copy protected. Do not run `storage-migrate` or `--resume` on it.
4. Only if continuing on the original machine, confirm the backup and the three original paths. Keep all services offline. Use the original `mpa doctor --resume ID` with the maintenance ID to lift the pause on that machine. Migrate with the new program. If interrupted, retry with the same paths.

   ```sh
   agent-channel --state-dir "${AGENT_CHANNEL_STATE_DIR:?}" storage-migrate --data-dir "${MPA_DATA_DIR:?}" --memory-dir "${AGENT_MEMORY_DIR:?}"
   ```

5. Repeat the read-only check in step 2. Compare identities, orders, submissions, authority, notifications and outstanding receipts before starting the matching daemon, clients and plugins. The upgraded mailbox requires writer 58.
6. For rollback, drain again and preserve a verified backup of the newer state. Reconcile new work, publications and outstanding external operations. Restore the matching old backup with the old binaries in isolation. Never downgrade a live database or resend an external operation from a stale backup.

If preflight reports a missing memory table, stop and preserve the files. Check a complete backup in isolation. Never create the missing table by hand. A first initialization interrupted before any tables commit can be retried when preflight recognizes the empty SQLite header.

| Inventory group | Meaning |
| --- | --- |
| `continue` | Previously enabled work eligible for another claim. Identity, dependencies and occupancy are checked again |
| `held` | Old queues, unknown origins, possible duplicates, drafts, explicit holds or other blockers |
| `reconcile` | Prior finite permissions, uncertain effects or in-flight attempts. Check receipts first |
| `closed` | Completed or consolidated orders retain their IDs and evidence |
| `retired` | Historical records for audit. Exhaustion does not block new assignments |

After inspection, the original operator can use `mpa -p app resume OLD_ID "review note"`. Add `--reconciled` only after checking a prior finite permission and its receipts. Outstanding attempts still block resumption. For a confirmed duplicate use `mpa -p app merge-history OLD_ID KEEP_ID "reason"`. The original remains linked and the surviving order keeps its authority. Resolve active dependencies and outstanding decisions first.

A follow-up from an older release may still be waiting for its result. On the first live start, the service checks the original conversation, project instance, order revision, permissions and expiry. An eligible unread result creates a local receipt without repeating the assignment. If the service cannot verify a wait, inspect its original receipt. [Review the discussion](meetings.zh-CN.md) before responding to a legacy meeting invitation of uncertain origin.

Clients check for the `order.dispatch.v1` capability. A legacy queue-only request stays queued. On an error about retired parameters, update the client and check the original request ID for an existing receipt.

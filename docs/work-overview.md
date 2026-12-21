# Find a blocker in Work

Open `mpa`. Press **Tab** from Conversation to open **Work**. The page lists active and paused projects on this daemon. An on-demand project shows scheduling and goal authorizations. A resident project shows its current team and any available work records.

1. Press **B** for projects with issues and open one with **Enter**. Press **/** and type part of the task name or ID to narrow the list. **Enter** applies the search. An empty search clears the text.
2. Open a task to see who can move it forward, its blockers, acceptance criteria and evidence. Open an upstream task to follow a dependency. Use **PgUp/PgDn** to read long details. **Esc** returns one level and keeps the selection and filter.
3. Use **D** to find decisions you can make. A task's **Review in project** opens the project's existing review flow. Review the project, operation and consequences before pressing **Y** to submit. Browsing never approves, schedules or runs work.
4. Press **Esc** until you return to your original draft. Jumping to another project for review keeps a separate editor.

| Keys | Action |
|---|---|
| Tab / Shift+Tab | Cycle through Conversation, Work, People and Settings |
| ? | Show page help. In a nonempty draft it types a question mark |
| ↑ ↓ / Home End | Select an item / move to the first or last item |
| → or N / ← or Esc | Open the next page when available / return one step |
| X / T / O | Return to the overview / open this team / open all project tasks |
| R / L / Q | Refresh or reconnect / change language / quit |

From Conversation, use `/work`, `/team`, `/tasks` or `/meeting`. With no project selected, choose the target first for project-specific shortcuts.

## Add a teammate

Open an active on-demand project and press **T** for the full **Team** list. These actions work with an empty team or an existing roster. Clear a member search first.

- Press **+** to open a separate, unsent request to the secretary.
- Press **M** to pick people manually. In the selector, **m** picks a member, **Enter** opens the review and **Y** applies it. **Esc** backs out. On a small screen, use **PgUp/PgDn** to read the roster.

**On team** marks an existing seat. Check any model warning shown next to it. **Added** on the receipt confirms the change. Press **Enter** to reload the team. A later project version prompts you to review the new roster.

## Read the counts

- Each task has one phase. A queued task has no active Run. A task can have several blocking reasons. **Issues** includes waiting, failed and unverified work as well as blockers requiring attention. A disabled executor, disabled automatic execution or a busy owner alone does not count as an issue.
- **Your decisions** counts distinct questions, proposals, staffing requests, meetings, deliveries and tasks awaiting user action. A parent waiting for a child or a staffing decision does not add a second decision. Leader reviews are separate.
- **Goals** lists each root. Accepted / total counts only its direct, non-cancelled subtasks. Cancelled subtasks have their own entry. A root needs its own acceptance even if every subtask passed. Open any count to see its tasks.
- **Runs** shows recorded start and end times plus requested and reported models. A missing report remains unverified. Retry attempts do not increase the task count.

## Local read API

Use the local administrator socket. Paired devices cannot list global work or subscribe to its updates. Check `work.overview.v1` in the secretary status capabilities. Older daemons still support their existing Conversation actions and `mpa --legacy`.

Send this body to `POST /api/v1/secretary` to find projects.

```json
{"action":"work.overview","view":"projects","filter":"attention","limit":32}
```

Copy both identifiers from a result. The following example looks up a project's tasks.

```json
{"action":"work.overview","view":"orders","project":"app","instance":"<instance>","query":"login"}
```

All views except `projects` require `project` and `instance`. Use `project`, `team`, `orders`, `decisions`, `meetings`, `deliveries` or `history` to browse. For `order` and `runs`, pass `order_id` as well. A recreated project gets a new instance. Reopen it from the project list.

The `team` view reports `staffing_available` for active projects without resident members. The service checks this again when you open the manual selector.

Responses include `observed_ms` and `items`. Project-scoped responses include the board `version`. Pages default to 32 items and accept a `limit` from 1 to 64. For the next page pass the returned `cursor` unchanged with the same query. New items before that boundary appear on a fresh first page. Changing the query or receiving `work_cursor_expired` requires dropping the cursor.

Daemons advertising `work.overview.events.v1` expose `GET /api/v1/secretary/work/events`. Subscribe before reading. Each notification tells the terminal to re-read its current view. Refresh after a stream gap or reconnect. The stream omits event bodies and task contents.

## Review a linked question

The terminal looks up the selected question by ID, even beyond the first 100 pending questions. A local administrator can pass `focus_question` and `expected_instance` to the director's `inbox` action. To send an answer, pass the same `expected_instance` to `POST /api/v1/projects/{name}/questions/{id}/answer` alongside `answer`. A stale link returns a conflict before any reply or Git grant is stored. The terminal sends a text reply only.

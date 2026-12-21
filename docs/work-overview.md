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
- Press **M** to pick people manually. If the team has no leader, use lowercase **l** to pick one. Use lowercase **m** to add a member. For each person, choose a host or model and press **Enter**. Back on the team page, press **Enter** to review and **Y** to apply. **Esc** backs out. On a small screen, use **PgUp/PgDn** to read the roster.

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

## Ask the secretary about work

Type **blocked projects** in Conversation for a cross-project answer. In an open project, try **blockers**, **my decisions**, **group progress** or **project overview**. A named progress answer can also point to a person or task. For duplicate names, try **What is Alex #42 blocked on?** or **What is @42 doing?** Use ASCII digits for member numbers. An explicit number must match a member of the current project. An invalid number cannot select someone else by name. Press **Ctrl+O** to search the related items, then **Enter** to open one. Long task and member labels show their identifiers on a separate line when space is tight. A meeting opens in its own room. **Esc** returns to the prior page and draft.

For the reverse path, select a task, project, member, meeting or group and press **A**. The local question editor names the selected object and immediately checks its current progress. Ask about **progress**, **blockers** or **my decisions**. This editor queries only the local daemon. It does not send chat, start a model, authorize an operation or change a task. Press **Esc** to leave it.

**Ctrl+O** also opens the reviewed member from a configuration preview or receipt. On a history, delivery or run entry with a related task, **A** asks about that task. On a meeting in **Your decisions**, it asks about the selected meeting. Press **Ctrl+R** in the local editor to refresh the answer.

A link uses the original project instance and service-issued IDs. A reused Agent number cannot stand in for the previous identity. If a target is unavailable, return to the list and refresh with **R**. Text resembling a command or link in a message, task title or model reply is plain text.

The `work.links.v1` capability adds a local read operation on the secretary endpoint. This example asks about a specific task.

```json
{"action":"work.answer","topic":"progress","project":"app","instance":"<instance>","order_id":"<order>"}
```

The `attention` filter uses the same rule for a project, person or group. A group’s `blocked` total includes every task with a blocker. Waiting for an available owner, enabling automatic runs or enabling an executor can explain a queued task without requiring operator attention.

Topics include `progress`, `attention` and `decisions`. Use `groups` for the project group list. Choose one target within an instance using `order_id`, `meeting_id`, `group_id` or both `agent_id` and `identity`. Use `lines` for a short summary and `links` to request the relevant read views. Each destination checks access again. For an accepted or cancelled task, **Former owner** opens the verified participant’s history in that project. The link is omitted when the original identity cannot be verified.

Answers are excerpts. The terminal shows the first five summary entries and offers up to 32 related items under **Ctrl+O**. To search the rest, open the related project, group or person.

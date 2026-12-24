# Find a person and follow their work

Run `mpa` or `mpa 0` on the local machine. Press **Tab** twice from Conversation to open **People**. You can start here without selecting a project. The directory includes idle agents and service roles.

| To | In People |
|---|---|
| Find an agent | Press **/**, type a name or part of an ID and press **Enter**. Use `#8412` to match that number exactly. **P** filters by project, **F** by role and **B** by workload. |
| Open a workspace | Select the person and press **Enter**. Use the left and right arrows or **1–5** for Overview, Orders, Runs, Appointments and Configuration. |
| Focus on one project | Press **4**, select an appointment and press **Enter**. This narrows the counts, work, Runs and settings together. Choose **P → All** to see all projects again. |
| Follow a task or attempt | Press **2** or **3**. Search with **/**, filter by state with **F** or by the last day, week or 30 days with **T**. Open a row with **Enter**. If another page exists, select it at the end of the list. |
| Change one appointment | Press **5**, select the project and role, then press **Enter**. Review the agent ID and the proposed change before pressing **Y**. A claimed Run keeps its original settings. |
| Inspect [project groups](groups.md) | Select a project with **P** and press **G**. You can also press **G** on a project appointment under Appointments or Configuration. |
| Ask the secretary | Select an active or paused project on the person's page and press **A** to ask about that person. To ask about a specific order, press **Enter** to open it first, then press **A**. |
| Read and return | **PgUp** and **PgDn** scroll the details. **X** clears filters, **R** refreshes, **Esc** goes back, **D** returns to the directory, and **?** opens help. |

## Read a person's history

Overview counts each task once under its owner. A former owner can still find a transferred task as a historical participant. Open tasks come first. Retries appear as separate Runs. A person can be on the team even when they have no active host.

A Run needs a recorded identity at claim time and a matching project instance. Older records without reliable identity remain in the original project's history. A reused agent number or project name cannot inherit them. Reopen a stale link from the directory to select the current identity.

Missing host reports remain unverified. A missing end event leaves the result unknown. The page shows recorded evidence references and report times without exposing personal messages, private memories, credentials, raw tool arguments or raw model replies. Reading the page does not start a Run or call a model.

When **Check assignment** appears, inspect the original project, any submitted report and the last Run. A child task without reliable ownership evidence remains in its project. Wait for any active Run to finish. The operator or project leader can use [`reassign`](workflows.md#工单操作) to assign an open child task to a verified current member other than the project leader, even if that member has the same number. Reassignment returns the task to `READY` and existing permissions may allow billable work to start immediately.

A resident cannot replay the previous holder’s work receipts. If you see `request_id_conflict`, check the task and its history before taking further action. The same person can reuse verified [work memories](memory-api.md#work-order-retrieval) after a rename or reappointment. A new holder of the same number cannot recall them.

## Local read API

Use `POST /api/v1/secretary` on the local administrator's Unix socket. Check for `people.workspace.v1` in the `status` capabilities. Paired devices and HTTP administrator tokens cannot access these queries. Older daemons retain project team views and `run.history`.

```sh
mpa_project secretary '{"action":"people.list","q":"Alex","limit":20}'
mpa_project secretary '{"action":"people.workspace","agent_id":"8412","identity":"<identity>","section":"orders"}'
mpa_project secretary '{"action":"people.workspace","agent_id":"8412","identity":"<identity>","section":"runs","project":"app","instance":"<instance>"}'
```

`people.list` returns `items` and `projects`. It accepts `q`, `role` and `load`. Load filters include `idle`, `assigned`, `active`, `queued`, `waiting`, `review` and `failed`. Copy both `id` and `identity` from a directory entry into `agent_id` and `identity`. A project filter requires both `project` and `instance`.

`people.workspace` returns `person`, `counts`, `current`, `appointments`, `reports` and the current page of `items`. Select `summary`, `orders`, `runs`, `appointments` or `configuration` with `section`. For orders and Runs use `state`, `q`, `from_ms` and `until_ms` to narrow results. Both time bounds are inclusive Unix milliseconds. Orders use their latest known update time and Runs use their start time.

Pages default to 24 items. Set `limit` from 1 to 50. Send `next_cursor` as `cursor` with the unchanged query to read the next page. Drop the cursor when you change the person, project or filters.

The terminal opens the model picker with `view=appointment` and copies `project`, `instance`, `mode`, `role`, `agent_id`, `person_id`, `identity`, `appointment` and `version` from the selected appointment. A service seat uses `secretary` or `manager` as its `agent_id`. Its `person_id` still identifies the person. Refresh and reselect if the assignment, identity or revision has changed.

Before editing from a person's page, check `capabilities` on `POST /api/v1/models` (`{"action":"list"}`) for `models.appointment.v1` and pass the nine appointment fields as `expected_appointment` with preview, confirm, clear, or new-profile requests. In local 1-on-1 chat, the built-in secretary can directly query the same read-only directory and per-appointment configuration (`people` and `staff_config`) without permission prompts; paired devices and HTTP administrator tokens remain excluded.

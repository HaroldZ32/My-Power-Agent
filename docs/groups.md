# Organize work into project groups

Create named groups within one project. A member can join several groups. The contact must be a current member and receives no extra permissions to dispatch or accept work. The existing concurrency limit for that agent still applies.

## Use the terminal

Open `mpa` or `mpa 0`, press **Tab** for [Work](work-overview.md), open a project or its team and press **G**. From a task, **G** opens its primary group. From [People](people.md), press **P** to select the project and **G** for its groups.

| To | In Project groups |
|---|---|
| Find a group | Use **/** to search by group name, group ID, member name or `#agent_id`. **F** cycles between active, archived and all groups. **X** clears the list filter. Use the project and group ID to distinguish duplicate names. |
| Inspect work | Press **Enter** for the contact, members, primary orders, blockers and pending decisions. Collaborations and historical records appear separately. |
| Create | Press **N**, enter the name and press **Enter**. Select members with **Space** and set or clear the contact with **C**. You can start with an empty group. |
| Edit | Inside a group, press **E** to rename or **M** to change members and the contact. Select a member and press **T** to move them. To keep both memberships, add them with **M** in the destination group. |
| Assign a task | Select an open primary order and press **G**. Mark collaborating groups with **Space**, select the primary group and press **Enter**. Choose **Ungrouped** to remove the primary assignment. |
| Archive | Press **X** inside a group. Archiving ends current memberships and clears the contact. Existing orders stay with the group until you move them. |
| Review and save | Press **Enter** to review. Use **↑ ↓** to inspect the people and open orders affected. Press **Y** to save or **Esc** to cancel. If anything changed, cancel, press **R** and review a fresh selection. |
| Follow a link | Press **Enter** on a member or an order. Open dependencies from task details across groups in that project. On daemons supporting follow-up questions, press **A** to ask about the current group. **Esc** goes back one step. **D** opens the group list. |

Each order counts only once, under its primary group or **Ungrouped**. An order with multiple blockers counts once as blocked. Work waiting solely for automatic execution, an enabled executor or a free owner counts as blocked but does not enter the Work page's **Issues** filter on that basis alone. A parent waiting for a child adds no extra user decision.

For an ungrouped open order, the assignment page suggests a group if the owner has exactly one verified active membership. The user must still confirm it. Moving, renaming or rehiring someone never moves their existing orders. A returning team member needs a new group membership. Groups retain earlier memberships, primary assignments and collaborations. A missing creation time on an old order shows as unknown.

## Local API

Use `POST /api/v1/secretary` through the local administrator's Unix socket. Paired devices and HTTP administrator tokens cannot access this service. Reads, previews and saves do not launch hosts, send messages or call models. Check the `status` capabilities for `work.groups.v1`.

```sh
mpa_project secretary '{"action":"status"}'
mpa_project secretary '{"action":"groups.list","project":"app","instance":"<instance>"}'
mpa_project secretary '{"action":"groups.detail","project":"app","instance":"<instance>","group_id":"ungrouped"}'
```

Every group operation requires the live `project` and `instance`. Recreating a project with the same name invalidates its old links and receipts. The list returns `version`, `groups`, `ungrouped` and the active `roster`. Add `order_id` for its `owner_group_id`. Details return `group`, `members`, `orders`, `collaborating`, `membership_history` and `order_history`.

Copy the full `group_id` from the list. For each appointment reference, copy exactly `agent_id`, `identity` and `appointment` from a roster entry.

| `plan.kind` | Other fields in `plan` |
|---|---|
| `create` | `name`, a `members` array of appointment references and an optional member ID in `contact` |
| `members` | `group_id`, the complete replacement `members` array and `contact`. Omit the contact to clear it. |
| `move` | Source group ID in `from`, destination `group_id` and one appointment reference in `member` |
| `rename` | `group_id` and `name`. The ID stays the same. |
| `archive` | `group_id` |
| `assign` | `order_id`, primary `group_id` or `ungrouped`, and a `collaborators` array of other group IDs |

Send `groups.preview` with the project scope, list `version` and `plan`. Review `groups`, `affected` and `unfinished`. After approval, keep the same request fields, change `action` to `groups.apply` and add the returned `review_id` plus a unique `request_id`. After an interruption, look up `groups.receipt` with the same scope and request ID or retry the identical confirmation. A replay returns the recorded receipt. Reusing an ID for a different request, submitting a stale version or changing the reviewed inputs fails.

The mailbox backup includes group records, memberships, order assignments and receipts. Writer version 38 installs the group tables and constraints in a single transaction. Keep a verified backup before upgrading.

## Check locally

The following scripts use disposable identities, two temporary projects, disabled hosts and a local socket. The full checks use tmux. For an API-only group check, add `--api-only` to the `work_groups.py` command. The last script times 16 list requests after creating 128 groups with the same name and reassigning 40 of 80 shared orders.

```sh
cargo build --locked --release --bins
python3 -B tests/e2e/people_workspace.py
python3 -B tests/e2e/work_groups.py
python3 -B tests/e2e/group_scale.py
```

To rerun [the H3 scenario](plan-m36-m42.zh-CN.md#joint), put tmux, Node.js and Pi with a loadable local SDK on `PATH`. The script uses a temporary home, disposable credentials and a loopback model for one real Pi submission. It follows a dependency across groups, checks the owner's run and evidence, distinguishes two people with the same name, switches projects and returns from a secretary follow-up to the original draft. Browsing should leave the model call count unchanged.

```sh
python3 -B tests/e2e/workspace_journey.py
```

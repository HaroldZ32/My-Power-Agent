//! Transaction-local mandatory waits. Follow only structural references
//! reachable from a new edge. A stored issue, message or project relation
//! alone does not make two orders depend on one another.
use super::*;

mod dispatch;
pub(super) use dispatch::check_dispatch;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(super) use tests::isolated;

pub(super) fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = tests::ENABLED.get() {
        return on;
    }
    std::env::var("MPA_EFFECTIVE_WAITS").as_deref() == Ok("on")
}

// A step is an opaque, version-bound readiness point in one namespace.
// In particular, producing a candidate is distinct from accepting its
// business order. No node or path is returned in a protocol response.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Point {
    Order(String, String),
    Step(String, &'static str, String),
}

impl Point {
    pub(super) fn order(uid: &str, id: &str) -> Self {
        Self::Order(uid.to_owned(), id.to_owned())
    }

    pub(super) fn step(uid: &str, kind: &'static str, key: &str) -> Self {
        Self::Step(uid.to_owned(), kind, key.to_owned())
    }
}

/// Waiting step -> required readiness point.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Wait(pub(super) Point, pub(super) Point);

#[derive(Default)]
struct Local {
    open: BTreeMap<String, String>,
    waits: BTreeSet<Wait>,
}

impl Local {
    fn add(
        &mut self,
        uid: &str,
        id: &str,
        state: &str,
        parent: Option<&str>,
        dependencies: &[String],
        issues: &BTreeSet<String>,
    ) {
        if matches!(state, "ACCEPTED" | "CANCELLED") {
            return;
        }
        self.open.insert(id.to_owned(), state.to_owned());
        let order = Point::order(uid, id);
        if let Some(root) = parent {
            self.waits
                .insert(Wait(Point::order(uid, root), order.clone()));
        }
        for dep in dependencies {
            self.waits
                .insert(Wait(order.clone(), Point::order(uid, dep)));
        }
        for issue in issues {
            self.waits
                .insert(Wait(order.clone(), Point::step(uid, "issue", issue)));
        }
    }

    fn active(mut self) -> Self {
        let open = |point: &Point| match point {
            Point::Order(_, id) => self.open.contains_key(id),
            Point::Step(..) => true,
        };
        self.waits.retain(|Wait(from, to)| open(from) && open(to));
        self
    }

    fn proposed(uid: &str, b: &Board) -> Self {
        let mut local = Self::default();
        for o in b.orders.iter().filter(|o| o.merged_into.is_none()) {
            local.add(
                uid,
                &o.id,
                &o.state,
                o.parent.as_deref(),
                &o.depends_on,
                &o.issues,
            );
        }
        local.active()
    }

    fn stored(db: &Connection, uid: &str) -> Result<Self> {
        // Do not load private order bodies, project content or model data.
        let mut query = db.prepare_cached(
            "SELECT o.value->>'id',o.value->>'state',o.value->>'parent',
                    coalesce(o.value->>'depends_on','[]'),coalesce(o.value->>'issues','[]')
             FROM project_instances i JOIN work_boards b ON b.project=i.project,
                  json_each(b.body,'$.orders') o
             WHERE i.uid=? AND o.value->>'merged_into' IS NULL
                AND o.value->>'state' NOT IN ('ACCEPTED','CANCELLED')",
        )?;
        let mut rows = query.query([uid])?;
        let mut local = Self::default();
        while let Some(r) = rows.next()? {
            let deps: Vec<String> = decode(r.get(3)?)?;
            local.add(
                uid,
                &r.get::<_, String>(0)?,
                &r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?.as_deref(),
                &deps,
                &decode(r.get(4)?)?,
            );
        }
        Ok(local.active())
    }
}

/// Construct per writer transaction. Additional consumers (ordinary
/// use steps or combined checks) register their effective prerequisites
/// with `require`, then check the whole proposed batch with `cyclic`.
/// Optional references, discussions and subscriptions have no edges.
pub(super) struct Check<'a> {
    db: &'a Connection,
    boards: BTreeMap<String, BTreeMap<String, String>>,
    expanded: BTreeSet<Point>,
    edges: BTreeMap<Point, BTreeSet<Point>>,
}

impl<'a> Check<'a> {
    pub(super) fn new(db: &'a Connection) -> Self {
        Self {
            db,
            boards: BTreeMap::new(),
            expanded: BTreeSet::new(),
            edges: BTreeMap::new(),
        }
    }

    pub(super) fn require(&mut self, Wait(from, to): Wait) {
        self.edges.entry(from).or_default().insert(to);
    }

    fn install(&mut self, uid: &str, local: Local) {
        for wait in local.waits {
            self.require(wait)
        }
        self.boards.insert(uid.to_owned(), local.open);
    }

    fn board(&mut self, uid: &str) -> Result<&BTreeMap<String, String>> {
        if !self.boards.contains_key(uid) {
            self.install(uid, Local::stored(self.db, uid)?);
        }
        Ok(&self.boards[uid])
    }

    fn issue_target(&mut self, uid: &str, id: &str) -> Result<Option<Wait>> {
        let target = self
            .db
            .query_row(
                "SELECT CASE WHEN body->>'verification' IS NOT NULL THEN caller ELSE provider END,
                    coalesce(body->>'verification',body->>'repair')
             FROM project_issues WHERE id=? AND caller=? AND body->>'state' IN
               ('FIXING','VERIFYING','DISPUTED')
               AND (body->>'verification' IS NOT NULL OR body->>'release' IS NULL)
               AND coalesce(body->>'verification',body->>'repair') IS NOT NULL",
                params![id, uid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((project, goal)) = target else {
            return Ok(None);
        };
        // A delivered repair can remain on the issue as evidence while
        // the caller is still choosing a verifier. It no longer blocks.
        if !self.board(&project)?.contains_key(&goal) {
            return Ok(None);
        }
        Ok(Some(Wait(
            Point::step(uid, "issue", id),
            Point::Order(project, goal),
        )))
    }

    fn expand(&mut self, point: &Point) -> Result<()> {
        if !self.expanded.insert(point.clone()) {
            return Ok(());
        }
        match point {
            Point::Order(uid, _) => {
                self.board(uid)?;
            }
            Point::Step(uid, "issue", id) => {
                if let Some(edge) = self.issue_target(uid, id)? {
                    self.require(edge)
                }
            }
            Point::Step(uid, "dispatch", op) => {
                for edge in self.dispatch_waits(uid, op)? {
                    self.require(edge)
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn cyclic(mut self, proposed: &[Wait]) -> Result<bool> {
        for edge in proposed {
            self.require(edge.clone())
        }
        for Wait(from, to) in proposed {
            let mut visited = BTreeSet::new();
            let mut next = vec![to.clone()];
            while let Some(point) = next.pop() {
                if point == *from {
                    return Ok(true);
                }
                if !visited.insert(point.clone()) {
                    continue;
                }
                self.expand(&point)?;
                if let Some(needs) = self.edges.get(&point) {
                    next.extend(needs.iter().cloned());
                }
            }
        }
        Ok(false)
    }
}

// Check changed waits only. Removing an edge or finishing independent
// work must remain possible in a component with a pre-existing dispute.
pub(super) fn board_cycle(db: &Connection, project: &str, b: &Board) -> Result<bool> {
    if !b
        .orders
        .iter()
        .any(|o| o.parent.is_some() || !o.depends_on.is_empty() || !o.issues.is_empty())
    {
        return Ok(false);
    }
    let uid = knowledge::uid(db, project)?;
    let next = Local::proposed(&uid, b);
    if next.waits.is_empty() {
        return Ok(false);
    }
    let before = Local::stored(db, &uid)?;
    let proposed = next
        .waits
        .difference(&before.waits)
        .cloned()
        .collect::<Vec<_>>();
    if proposed.is_empty() {
        return Ok(false);
    }
    let mut check = Check::new(db);
    check.install(&uid, next);
    check.cyclic(&proposed)
}

pub(super) fn issue_cycle(db: &Connection, here: &str, b: &Board, v: &Value) -> Result<bool> {
    let mut check = Check::new(db);
    check.install(here, Local::proposed(here, b));
    let Some(wait) = check.issue_target(field(v, "from")?, field(v, "id")?)? else {
        return Ok(false);
    };
    check.cyclic(&[wait])
}

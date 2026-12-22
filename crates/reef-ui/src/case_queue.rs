//! Pure logic behind the case console: deadlines, filtering, ordering, summary counts and the merged timeline.
//! Kept free of rendering so it is tested natively.
use reef_types::*;

const DAY: i64 = 86_400;

/// Where a case stands against its deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sla {
    /// Closed: no deadline to meet any more.
    Done,
    /// Opened before deadlines existed.
    None,
    /// Seconds past the deadline.
    Overdue(i64),
    /// Seconds left; under 24 hours.
    DueSoon(i64),
    /// Seconds left; 24 hours or more.
    OnTrack(i64),
}

pub fn sla(c: &Case, now: Ts) -> Sla {
    if c.status == CaseStatus::Closed {
        return Sla::Done;
    }
    match c.due_ts {
        None => Sla::None,
        Some(d) if d < now => Sla::Overdue(now - d),
        Some(d) if d - now < DAY => Sla::DueSoon(d - now),
        Some(d) => Sla::OnTrack(d - now),
    }
}

fn span(secs: i64) -> String {
    if secs >= DAY {
        format!("{} d", secs / DAY)
    } else if secs >= 3600 {
        format!("{} h", secs / 3600)
    } else {
        format!("{} min", (secs / 60).max(1))
    }
}

/// Text that stands on its own (the badge never relies on colour alone).
pub fn sla_text(s: Sla) -> String {
    match s {
        Sla::Done => "Closed".into(),
        Sla::None => "No deadline".into(),
        Sla::Overdue(x) => format!("Overdue by {}", span(x)),
        Sla::DueSoon(x) | Sla::OnTrack(x) => format!("Due in {}", span(x)),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusFilter {
    /// Everything not closed.
    #[default]
    Active,
    All,
    Open,
    Investigating,
    Waiting,
    Closed,
}

impl StatusFilter {
    pub const ALL: [StatusFilter; 6] = [StatusFilter::Active, StatusFilter::Open, StatusFilter::Investigating, StatusFilter::Waiting, StatusFilter::Closed, StatusFilter::All];
    pub fn label(self) -> &'static str {
        match self {
            StatusFilter::Active => "Active",
            StatusFilter::All => "All",
            StatusFilter::Open => "Open",
            StatusFilter::Investigating => "Investigating",
            StatusFilter::Waiting => "Waiting for approval",
            StatusFilter::Closed => "Closed",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            StatusFilter::Active => "active",
            StatusFilter::All => "all",
            StatusFilter::Open => "open",
            StatusFilter::Investigating => "investigating",
            StatusFilter::Waiting => "waiting",
            StatusFilter::Closed => "closed",
        }
    }
    pub fn from_key(k: &str) -> StatusFilter {
        StatusFilter::ALL.into_iter().find(|s| s.key() == k).unwrap_or_default()
    }
    fn admits(self, s: CaseStatus) -> bool {
        match self {
            StatusFilter::Active => s != CaseStatus::Closed,
            StatusFilter::All => true,
            StatusFilter::Open => s == CaseStatus::Open,
            StatusFilter::Investigating => s == CaseStatus::Investigating,
            StatusFilter::Waiting => s == CaseStatus::PendingClosure,
            StatusFilter::Closed => s == CaseStatus::Closed,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    pub status: StatusFilter,
    pub priority: Option<Priority>,
    pub mine: bool,
    pub unassigned: bool,
    pub text: String,
}

/// Cases that pass the filter, most urgent first: overdue, then higher priority, then earlier deadline, then newest.
pub fn visible(cases: &[Case], f: &Filter, me: &str, now: Ts) -> Vec<Case> {
    let needle = f.text.trim().to_lowercase();
    let mut v: Vec<Case> = cases
        .iter()
        .filter(|c| f.status.admits(c.status))
        .filter(|c| f.priority.is_none_or(|p| c.priority == p))
        .filter(|c| !f.mine || c.assignee.as_deref() == Some(me))
        .filter(|c| !f.unassigned || c.assignee.is_none())
        .filter(|c| needle.is_empty() || c.subject.to_lowercase().contains(&needle) || c.subject_name.to_lowercase().contains(&needle) || c.id.to_string() == needle || c.assignee.as_deref().is_some_and(|a| a.to_lowercase().contains(&needle)))
        .cloned()
        .collect();
    let rank = |c: &Case| -> (bool, std::cmp::Reverse<Priority>, i64, std::cmp::Reverse<u64>) {
        (!matches!(sla(c, now), Sla::Overdue(_)), std::cmp::Reverse(c.priority), c.due_ts.unwrap_or(i64::MAX), std::cmp::Reverse(c.id))
    };
    v.sort_by_key(rank);
    v
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub active: usize,
    pub overdue: usize,
    pub unassigned: usize,
    pub mine: usize,
    pub waiting: usize,
}

pub fn summary(cases: &[Case], me: &str, now: Ts) -> Summary {
    let mut s = Summary::default();
    for c in cases.iter().filter(|c| c.status != CaseStatus::Closed) {
        s.active += 1;
        s.overdue += matches!(sla(c, now), Sla::Overdue(_)) as usize;
        s.unassigned += c.assignee.is_none() as usize;
        s.mine += (c.assignee.as_deref() == Some(me)) as usize;
        s.waiting += (c.status == CaseStatus::PendingClosure) as usize;
    }
    s
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Activity,
    Note,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub ts: Ts,
    pub author: String,
    pub text: String,
    pub kind: Kind,
}

/// System activity and analyst notes in one chronological list (newest last; activity before notes at a tie).
pub fn timeline(c: &Case) -> Vec<Entry> {
    let mut v: Vec<Entry> = c.activity.iter().map(|n| Entry { ts: n.ts, author: n.author.clone(), text: n.text.clone(), kind: Kind::Activity }).chain(c.notes.iter().map(|n| Entry { ts: n.ts, author: n.author.clone(), text: n.text.clone(), kind: Kind::Note })).collect();
    v.sort_by_key(|e| (e.ts, e.kind == Kind::Note));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(id: u64, status: CaseStatus, priority: Priority, due: Option<Ts>, assignee: Option<&str>) -> Case {
        Case { id, opened_ts: 0, subject: format!("ACC-{id}"), subject_name: format!("Customer {id}"), alert_ids: vec![id], status, disposition: None, notes: vec![], approval_id: None, report_draft: String::new(), peak_severity: Severity::Medium, evidence: vec![], assignee: assignee.map(String::from), priority, due_ts: due, activity: vec![] }
    }

    #[test]
    fn deadline_states_and_wording() {
        let now = 1_000_000;
        let mk = |due| case(1, CaseStatus::Open, Priority::Medium, due, None);
        assert_eq!(sla(&mk(Some(now - 2 * DAY - 5)), now), Sla::Overdue(2 * DAY + 5));
        assert_eq!(sla_text(sla(&mk(Some(now - 2 * DAY - 5)), now)), "Overdue by 2 d");
        assert_eq!(sla_text(sla(&mk(Some(now + 5 * 3600)), now)), "Due in 5 h");
        assert_eq!(sla_text(sla(&mk(Some(now + 30)), now)), "Due in 1 min");
        assert_eq!(sla_text(sla(&mk(Some(now + 3 * DAY)), now)), "Due in 3 d");
        assert_eq!(sla(&mk(None), now), Sla::None);
        assert_eq!(sla(&case(1, CaseStatus::Closed, Priority::High, Some(now - 1), None), now), Sla::Done);
    }

    #[test]
    fn queue_orders_overdue_then_priority_then_deadline() {
        let now = 1_000_000;
        let cs = vec![
            case(1, CaseStatus::Open, Priority::Critical, Some(now + 100), None),
            case(2, CaseStatus::Open, Priority::Low, Some(now - 10), None),
            case(3, CaseStatus::Investigating, Priority::High, Some(now - 5), Some("dana")),
            case(4, CaseStatus::Open, Priority::Critical, Some(now + 50), None),
            case(5, CaseStatus::Closed, Priority::Critical, Some(now - 99), None),
        ];
        let ids = |f: &Filter| visible(&cs, f, "dana", now).iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids(&Filter::default()), [3, 2, 4, 1], "overdue first (higher priority first), then by priority and deadline; closed hidden");
        assert_eq!(ids(&Filter { status: StatusFilter::All, ..Default::default() }), [3, 2, 5, 4, 1], "closed cases are never overdue, so they sort by priority and deadline");
        assert_eq!(ids(&Filter { mine: true, ..Default::default() }), [3]);
        assert_eq!(ids(&Filter { unassigned: true, priority: Some(Priority::Critical), ..Default::default() }), [4, 1]);
        assert_eq!(ids(&Filter { text: " customer 2 ".into(), ..Default::default() }), [2]);
        assert_eq!(ids(&Filter { text: "DANA".into(), ..Default::default() }), [3], "search reaches the assignee");
        assert_eq!(ids(&Filter { status: StatusFilter::Closed, ..Default::default() }), [5]);
    }

    #[test]
    fn summary_counts_active_work_only() {
        let now = 1_000_000;
        let cs = vec![case(1, CaseStatus::Open, Priority::High, Some(now - 1), None), case(2, CaseStatus::Investigating, Priority::Low, Some(now + 9 * DAY), Some("dana")), case(3, CaseStatus::PendingClosure, Priority::Low, Some(now + DAY), Some("dana")), case(4, CaseStatus::Closed, Priority::Low, Some(now - 5), None)];
        assert_eq!(summary(&cs, "dana", now), Summary { active: 3, overdue: 1, unassigned: 1, mine: 2, waiting: 1 });
    }

    #[test]
    fn timeline_merges_activity_and_notes_in_time_order() {
        let mut c = case(1, CaseStatus::Investigating, Priority::Medium, None, None);
        c.activity = vec![Note { ts: 10, author: "sys".into(), text: "opened".into() }, Note { ts: 30, author: "dana".into(), text: "assigned".into() }];
        c.notes = vec![Note { ts: 20, author: "dana".into(), text: "called customer".into() }, Note { ts: 30, author: "dana".into(), text: "second look".into() }];
        let t = timeline(&c);
        assert_eq!(t.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), ["opened", "called customer", "assigned", "second look"]);
        assert_eq!(t[1].kind, Kind::Note);
    }

    #[test]
    fn filter_keys_round_trip() {
        for s in StatusFilter::ALL {
            assert_eq!(StatusFilter::from_key(s.key()), s);
        }
        assert_eq!(StatusFilter::from_key("???"), StatusFilter::Active);
    }
}

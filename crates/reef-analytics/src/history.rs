//! Per-account, time-ordered transaction history shared by the engine and the analytics worker.
use reef_types::*;
use std::collections::{HashMap, VecDeque};

pub const MAX_WINDOW_SECS: i64 = 90 * 86_400;

/// Per-account time-ordered history, pruned to [`MAX_WINDOW_SECS`] behind the newest entry.
#[derive(Default, Clone)]
pub struct History {
    by_account: HashMap<String, VecDeque<Txn>>,
}

impl History {
    pub fn record(&mut self, t: &Txn) {
        let q = self.by_account.entry(t.account.clone()).or_default();
        let pos = q.partition_point(|x| x.ts <= t.ts);
        q.insert(pos, t.clone());
        let newest = q.back().map(|x| x.ts).unwrap_or(t.ts);
        while q.front().is_some_and(|x| x.ts < newest - MAX_WINDOW_SECS) {
            q.pop_front();
        }
    }

    /// Transactions with `end - secs < ts <= end`.
    pub fn window<'a>(&'a self, account: &str, end: Ts, secs: i64) -> impl Iterator<Item = &'a Txn> + 'a {
        let lo = end - secs;
        self.by_account.get(account).into_iter().flat_map(move |q| {
            let from = q.partition_point(|x| x.ts <= lo);
            let to = q.partition_point(|x| x.ts <= end);
            q.range(from..to.max(from))
        })
    }

    pub fn accounts(&self) -> impl Iterator<Item = &String> {
        self.by_account.keys()
    }
}

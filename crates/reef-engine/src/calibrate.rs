//! Outcome calibration, ported from the AML system's `aml_feedback` crate.
//!
//! Three advisory tools; nothing here changes a rule, score or threshold by itself:
//! * [`Calibrator`]: isotonic (pool-adjacent-violators) map from risk score to observed probability.
//! * [`advise_threshold`]: the lowest alert threshold whose Wilson lower bound on precision reaches a target while
//!   keeping a minimum share of the positives, moved at most `max_step` points per cycle and never downwards (nothing
//!   below the floor of reviewed alerts has outcomes).
//! * [`rule_stats`]: per-rule precision, Wilson bounds and lift, with a suggested score.
//!
//! Positives come either from labels (back-tests) or from analyst outcomes: an alert escalated to a case counts as
//! confirmed, a dismissed alert as a false positive, open alerts are ignored. These statistics are conditional on
//! "was alerted and reviewed"; they cannot find missing rules or undetected activity.
use serde::Serialize;
use std::collections::BTreeMap;

/// Wilson score interval: (p, lower, upper).
pub fn wilson(pos: f64, n: f64, z: f64) -> (f64, f64, f64) {
    if n <= 0.0 {
        return (0.0, 0.0, 1.0);
    }
    let p = (pos / n).clamp(0.0, 1.0);
    let z2 = z * z;
    let denom = 1.0 + z2 / n;
    let centre = (p + z2 / (2.0 * n)) / denom;
    let half = z * ((p * (1.0 - p) / n + z2 / (4.0 * n * n)).max(0.0)).sqrt() / denom;
    (p, (centre - half).clamp(0.0, 1.0), (centre + half).clamp(0.0, 1.0))
}

#[derive(Clone, Debug, Serialize)]
pub struct Calibrator {
    /// (score, probability) knots, score ascending, probability non-decreasing.
    pub knots: Vec<(f64, f64)>,
}

impl Calibrator {
    /// `points`: (score, positive).
    pub fn fit(points: &[(f64, bool)]) -> Option<Calibrator> {
        let mut p: Vec<(f64, f64)> = points.iter().filter(|x| x.0.is_finite()).map(|&(s, y)| (s, y as u8 as f64)).collect();
        if p.len() < 2 {
            return None;
        }
        p.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut blocks: Vec<(f64, f64, f64)> = vec![]; // (weight, sum y, sum x)
        for (x, y) in p {
            blocks.push((1.0, y, x));
            while blocks.len() >= 2 {
                let n = blocks.len();
                let (a, b) = (blocks[n - 2], blocks[n - 1]);
                if a.1 / a.0 > b.1 / b.0 {
                    blocks.truncate(n - 2);
                    blocks.push((a.0 + b.0, a.1 + b.1, a.2 + b.2));
                } else {
                    break;
                }
            }
        }
        // Jeffreys smoothing: three confirmed alerts is evidence, not certainty.
        let mut knots: Vec<(f64, f64)> = blocks.iter().map(|b| (b.2 / b.0, (b.1 + 0.5) / (b.0 + 1.0))).collect();
        let mut top = 0.0f64;
        for k in knots.iter_mut() {
            top = top.max(k.1);
            k.1 = top;
        }
        knots.dedup_by(|b, a| (b.0 - a.0).abs() < 1e-12);
        Some(Calibrator { knots })
    }

    pub fn predict(&self, score: f64) -> f64 {
        let k = &self.knots;
        match k.iter().position(|x| x.0 >= score) {
            None => k.last().map(|x| x.1).unwrap_or(0.0),
            Some(0) => k[0].1,
            Some(i) => {
                let (a, b) = (k[i - 1], k[i]);
                if (b.0 - a.0).abs() < 1e-12 { b.1 } else { a.1 + (b.1 - a.1) * (score - a.0) / (b.0 - a.0) }
            }
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ThresholdRow {
    pub threshold: u8,
    pub reviewed: usize,
    pub confirmed: usize,
    pub precision_lower: f64,
    pub retained: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ThresholdAdvice {
    pub current: u8,
    pub recommended: u8,
    pub rows: Vec<ThresholdRow>,
    pub note: String,
}

/// `points`: (risk score, confirmed) for reviewed items. Only raising is ever recommended.
pub fn advise_threshold(points: &[(u8, bool)], current: u8, target_precision: f64, min_retained: f64, max_step: u8) -> ThresholdAdvice {
    let total_pos = points.iter().filter(|p| p.1).count();
    let mut rows = vec![];
    let mut best = None;
    for thr in (current..=99).step_by(1) {
        let sel: Vec<_> = points.iter().filter(|p| p.0 >= thr).collect();
        let pos = sel.iter().filter(|p| p.1).count();
        let (_, lo, _) = wilson(pos as f64, sel.len() as f64, 1.96);
        let retained = if total_pos == 0 { 0.0 } else { pos as f64 / total_pos as f64 };
        if thr % 5 == 0 || thr == current {
            rows.push(ThresholdRow { threshold: thr, reviewed: sel.len(), confirmed: pos, precision_lower: lo, retained });
        }
        if best.is_none() && lo >= target_precision && retained >= min_retained {
            best = Some(thr);
        }
    }
    let (recommended, note) = if total_pos < 10 {
        (current, format!("only {total_pos} confirmed alerts: too few to recommend a change"))
    } else if let Some(b) = best {
        let step = b.saturating_sub(current).min(max_step);
        (current + step, if step < b - current { format!("target reached at {b}; limited to +{max_step} per cycle") } else { format!("lowest threshold meeting precision lower bound {target_precision:.2} while keeping {:.0}% of confirmed alerts", min_retained * 100.0) })
    } else {
        (current, "no threshold meets the precision target with the retention floor".into())
    };
    ThresholdAdvice { current, recommended, rows, note }
}

#[derive(Clone, Debug, Serialize)]
pub struct RuleStat {
    pub rule: String,
    pub hits: usize,
    pub positives: usize,
    pub precision: f64,
    pub precision_lower: f64,
    pub precision_upper: f64,
    /// precision / overall positive rate
    pub lift: f64,
    /// Single-rule precision lower bound as a 5-95 score. Only filled with at least `min_hits` hits.
    pub suggested_score: Option<u8>,
}

/// `obs`: for each reviewed item, the rules that fired and whether it was positive.
pub fn rule_stats<'a>(obs: impl IntoIterator<Item = (&'a [String], bool)>, min_hits: usize) -> Vec<RuleStat> {
    let mut per: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let (mut n, mut pos) = (0usize, 0usize);
    for (rules, y) in obs {
        n += 1;
        pos += y as usize;
        for r in rules {
            let e = per.entry(r.as_str()).or_default();
            e.0 += 1;
            e.1 += y as usize;
        }
    }
    let base = if n == 0 { 0.0 } else { pos as f64 / n as f64 };
    let mut out: Vec<RuleStat> = per
        .into_iter()
        .map(|(rule, (hits, p))| {
            let (prec, lo, hi) = wilson(p as f64, hits as f64, 1.96);
            RuleStat { rule: rule.into(), hits, positives: p, precision: prec, precision_lower: lo, precision_upper: hi, lift: if base > 0.0 { prec / base } else { 0.0 }, suggested_score: (hits >= min_hits).then(|| (lo * 100.0).round().clamp(5.0, 95.0) as u8) }
        })
        .collect();
    out.sort_by(|a, b| b.lift.total_cmp(&a.lift).then(b.hits.cmp(&a.hits)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wilson_bounds_behave() {
        let (p, lo, hi) = wilson(50.0, 100.0, 1.96);
        assert!((p - 0.5).abs() < 1e-12 && lo > 0.39 && hi < 0.61);
        assert_eq!(wilson(0.0, 0.0, 1.96).1, 0.0);
    }

    #[test]
    fn isotonic_is_monotone_and_smoothed() {
        let pts: Vec<(f64, bool)> = (0..200).map(|i| (i as f64 / 2.0, (i % 7 == 0) || i > 150)).collect();
        let c = Calibrator::fit(&pts).unwrap();
        assert!(c.knots.windows(2).all(|w| w[0].1 <= w[1].1));
        assert!(c.predict(95.0) > c.predict(5.0));
        assert!(c.knots.iter().all(|k| k.1 < 1.0), "Jeffreys smoothing keeps probabilities below 1");
    }

    #[test]
    fn threshold_only_moves_up_and_by_a_bounded_step() {
        // Scores 40..60 are mostly false positives, 70+ are confirmed.
        let mut pts = vec![];
        for s in 40..60u8 { for k in 0..10 { pts.push((s, k == 0)); } }
        for s in 70..90u8 { for _ in 0..5 { pts.push((s, true)); } }
        let a = advise_threshold(&pts, 40, 0.5, 0.7, 10);
        assert!(a.recommended > 40 && a.recommended <= 50, "{a:?}");
        assert_eq!(advise_threshold(&pts[..5], 40, 0.5, 0.7, 10).recommended, 40);
    }

    #[test]
    fn rule_stats_ranks_by_lift() {
        let good = vec!["a".to_string()];
        let noisy = vec!["b".to_string()];
        let mut obs: Vec<(&[String], bool)> = vec![];
        for i in 0..100 { obs.push((&good, i < 90)); obs.push((&noisy, i < 5)); }
        let s = rule_stats(obs, 30);
        assert_eq!(s[0].rule, "a");
        assert!(s[0].suggested_score.unwrap() > s[1].suggested_score.unwrap());
    }
}

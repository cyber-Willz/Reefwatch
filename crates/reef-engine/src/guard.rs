//! Failed-sign-in throttle. Each client has a score that halves every `HALF_LIFE` seconds; reaching `LIMIT`
//! blocks that client for `BLOCK` seconds.
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;

const LIMIT: f64 = 10.0;
const HALF_LIFE: f64 = 60.0;
const BLOCK: u64 = 60;
const MAX_CLIENTS: usize = 4096;

#[derive(Default)]
struct State {
    clients: HashMap<IpAddr, (f64, u64, u64)>,
    failures: u64,
    refused: u64,
}

#[derive(Default)]
pub struct Guard(Mutex<State>);

fn decayed((score, at, _): (f64, u64, u64), now: u64) -> f64 {
    score * 0.5f64.powf(now.saturating_sub(at) as f64 / HALF_LIFE)
}

impl Guard {
    /// Loopback is never blocked, so a local reverse proxy or the operator cannot be locked out.
    pub fn blocked(&self, ip: IpAddr, now: u64) -> bool {
        let mut s = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let hit = !ip.is_loopback() && s.clients.get(&ip).is_some_and(|c| now < c.2);
        if hit {
            s.refused += 1;
        }
        hit
    }

    pub fn failed(&self, ip: IpAddr, now: u64) {
        let mut s = self.0.lock().unwrap_or_else(|p| p.into_inner());
        s.failures += 1;
        if s.clients.len() >= MAX_CLIENTS && !s.clients.contains_key(&ip) {
            // Full table: drop the quietest client to stay bounded.
            if let Some(k) = s.clients.iter().min_by(|a, b| (a.1 .2 > now).cmp(&(b.1 .2 > now)).then(decayed(*a.1, now).total_cmp(&decayed(*b.1, now)))).map(|(k, _)| *k) {
                s.clients.remove(&k);
            }
        }
        let c = s.clients.entry(ip).or_insert((0.0, now, 0));
        let score = decayed(*c, now) + 1.0;
        // A small tolerance so ten quick failures count even if a second ticks over between them.
        *c = if score >= LIMIT - 0.5 { (0.0, now, now + BLOCK) } else { (score, now, c.2) };
    }

    pub fn status(&self, now: u64) -> serde_json::Value {
        let s = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let blocked: Vec<String> = s.clients.iter().filter(|(ip, c)| !ip.is_loopback() && now < c.2).map(|(ip, _)| ip.to_string()).collect();
        serde_json::json!({ "failed_sign_ins": s.failures, "refused_requests": s.refused, "blocked": blocked })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_then_recovers_and_spares_loopback() {
        let g = Guard::default();
        let (remote, local): (IpAddr, IpAddr) = ("203.0.113.7".parse().unwrap(), "127.0.0.1".parse().unwrap());
        for _ in 0..10 {
            g.failed(remote, 100);
            g.failed(local, 100);
        }
        assert!(g.blocked(remote, 100));
        assert!(!g.blocked(local, 100));
        assert!(g.blocked(remote, 159));
        assert!(!g.blocked(remote, 160));
    }
}

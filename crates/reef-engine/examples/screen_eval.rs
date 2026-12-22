//! Screen a query file against a watchlist file. usage: screen_eval <watchlist.csv> <queries.csv> <out.csv> [threshold]
//! queries: query,kind,expected   out: query,kind,expected,top_match,top_score,top_list,hits,ms
use reef_engine::screening::{parse_watchlist_csv, Screener};
use std::io::Write;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let entries = parse_watchlist_csv(&std::fs::read_to_string(&a[0])?)?;
    let thr: f64 = a.get(3).and_then(|v| v.parse().ok()).unwrap_or(reef_engine::engine::SCREEN_THRESHOLD);
    let t0 = std::time::Instant::now();
    let s = Screener::new(entries, thr);
    eprintln!("indexed {} entries in {:.2}s (threshold {thr})", s.len(), t0.elapsed().as_secs_f64());
    let mut out = std::io::BufWriter::new(std::fs::File::create(&a[2])?);
    writeln!(out, "query,kind,expected,top_match,top_score,top_list,hits,us,why")?;
    let text = std::fs::read_to_string(&a[1])?;
    let (mut n, t1) = (0usize, std::time::Instant::now());
    for l in text.lines().skip(1) {
        let f: Vec<&str> = l.splitn(3, ',').collect();
        let t = std::time::Instant::now();
        let h = s.screen(f[0]);
        let us = t.elapsed().as_micros();
        let top = h.first();
        writeln!(out, "{},{},{},{},{},{},{},{},{}", f[0], f[1], f[2], top.map(|x| x.matched.replace(',', " ")).unwrap_or_default(), top.map(|x| x.score.to_string()).unwrap_or_default(), top.map(|x| x.list.clone()).unwrap_or_default(), h.len(), us, top.map(|x| x.why.replace(',', ";")).unwrap_or_default())?;
        n += 1;
    }
    eprintln!("{n} queries in {:.1}s ({:.0} ms each)", t1.elapsed().as_secs_f64(), t1.elapsed().as_secs_f64() * 1000.0 / n as f64);
    Ok(())
}

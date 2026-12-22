//! Name screening against operator-supplied watchlists.
//!
//! Algorithms are textbook (Jaro-Winkler string similarity, Soundex phonetic code) implemented from
//! their published definitions. **No real sanctions or PEP data ships with Reefwatch**: the bundled
//! list is synthetic and clearly labelled. Operators load their own lists from licensed sources.
use reef_types::ScreenHit;

#[derive(Clone, Debug)]
pub struct WatchEntry {
    pub name: String,
    pub aliases: Vec<String>,
    pub list: String,
    pub country: String,
}

struct Indexed {
    entry: WatchEntry,
    /// Primary name then each alias: display text, token ids into the vocabulary.
    forms: Vec<(String, Vec<u32>)>,
}

pub struct Screener {
    items: Vec<Indexed>,
    /// Distinct tokens over all forms, their soundex codes and how many forms contain each.
    vocab: Vec<String>,
    vocab_soundex: Vec<String>,
    df: Vec<u32>,
    pub threshold: f64,
}

const HONORIFICS: &[&str] = &["mr", "mrs", "ms", "miss", "dr", "prof", "sir", "hon", "the", "sr", "jr"];

fn fold(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => 'a',
        'ç' | 'ć' | 'č' => 'c',
        'è' | 'é' | 'ê' | 'ë' | 'ē' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'ī' => 'i',
        'ñ' | 'ń' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => 'o',
        'ù' | 'ú' | 'û' | 'ü' | 'ū' => 'u',
        'ý' | 'ÿ' => 'y',
        'š' | 'ś' => 's',
        'ž' | 'ź' | 'ż' => 'z',
        'ß' => 's',
        other => other,
    }
}

pub fn tokens(name: &str) -> Vec<String> {
    let s: String = name.to_lowercase().chars().map(fold).map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    s.split_whitespace().filter(|t| !HONORIFICS.contains(t)).map(String::from).collect()
}

pub fn jaro(a: &[char], b: &[char]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let range = (a.len().max(b.len()) / 2).saturating_sub(1);
    let mut am = vec![false; a.len()];
    let mut bm = vec![false; b.len()];
    let mut matches = 0usize;
    for i in 0..a.len() {
        let lo = i.saturating_sub(range);
        let hi = (i + range + 1).min(b.len());
        for j in lo..hi {
            if !bm[j] && a[i] == b[j] {
                am[i] = true;
                bm[j] = true;
                matches += 1;
                break;
            }
        }
    }
    if matches == 0 {
        return 0.0;
    }
    let mut k = 0usize;
    let mut trans = 0usize;
    for i in 0..a.len() {
        if am[i] {
            while !bm[k] {
                k += 1;
            }
            if a[i] != b[k] {
                trans += 1;
            }
            k += 1;
        }
    }
    let m = matches as f64;
    (m / a.len() as f64 + m / b.len() as f64 + (m - trans as f64 / 2.0) / m) / 3.0
}

pub fn jaro_winkler(a: &str, b: &str) -> f64 {
    let (ac, bc): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let j = jaro(&ac, &bc);
    let prefix = ac.iter().zip(bc.iter()).take(4).take_while(|(x, y)| x == y).count() as f64;
    j + prefix * 0.1 * (1.0 - j)
}

pub fn soundex(word: &str) -> String {
    let mut chars = word.chars().filter(|c| c.is_ascii_alphabetic());
    let Some(first) = chars.next() else { return String::new() };
    let code = |c: char| match c.to_ascii_lowercase() {
        'b' | 'f' | 'p' | 'v' => '1',
        'c' | 'g' | 'j' | 'k' | 'q' | 's' | 'x' | 'z' => '2',
        'd' | 't' => '3',
        'l' => '4',
        'm' | 'n' => '5',
        'r' => '6',
        _ => '0',
    };
    let mut out = String::new();
    out.push(first.to_ascii_uppercase());
    let mut prev = code(first);
    for c in chars {
        let d = code(c);
        let is_hw = matches!(c.to_ascii_lowercase(), 'h' | 'w');
        if d != '0' && d != prev {
            out.push(d);
        }
        if !is_hw {
            prev = d;
        }
        if out.len() == 4 {
            break;
        }
    }
    while out.len() < 4 {
        out.push('0');
    }
    out
}

struct Cmp2 {
    score: f64,
    why: String,
}

/// Similarity of two tokens. Very short tokens (3 characters or fewer) match only exactly, so "rss" is not "ross";
/// a single letter matches a token that starts with it (an initial).
fn token_sim(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let (la, lb) = (a.chars().count(), b.chars().count());
    if la == 1 && b.starts_with(a) || lb == 1 && a.starts_with(b) {
        return 0.8;
    }
    if la <= 3 || lb <= 3 {
        // One slip in a short token ("wi" for "wei") is a typo, anything else is a different word.
        return if la >= 2 && lb >= 2 && la.abs_diff(lb) <= 1 && a.chars().next() == b.chars().next() && within_one_edit(a, b) { 0.9 } else { 0.0 };
    }
    jaro_winkler(a, b)
}

/// True when `b` is `a` with one character inserted, deleted, substituted or two neighbours swapped.
fn within_one_edit(a: &str, b: &str) -> bool {
    let (x, y): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if x.len().abs_diff(y.len()) > 1 {
        return false;
    }
    let p = x.iter().zip(&y).take_while(|(c, d)| c == d).count();
    let s = x.iter().rev().zip(y.iter().rev()).take_while(|(c, d)| c == d).count();
    let (rx, ry) = (x.len() - p.min(x.len()), y.len() - p.min(y.len()));
    let s = s.min(rx).min(ry);
    let (rx, ry) = (rx - s, ry - s);
    rx <= 1 && ry <= 1 || (rx == 2 && ry == 2 && x[p] == y[p + 1] && x[p + 1] == y[p])
}

impl Screener {
    pub fn new(entries: Vec<WatchEntry>, threshold: f64) -> Screener {
        let mut ids: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
        let mut vocab: Vec<String> = vec![];
        let mut df: Vec<u32> = vec![];
        let mut intern = |t: &str, vocab: &mut Vec<String>, df: &mut Vec<u32>| -> u32 {
            *ids.entry(t.to_string()).or_insert_with(|| {
                vocab.push(t.to_string());
                df.push(0);
                (vocab.len() - 1) as u32
            })
        };
        let items: Vec<Indexed> = entries
            .into_iter()
            .map(|e| {
                let mut forms = vec![];
                for text in std::iter::once(&e.name).chain(e.aliases.iter()) {
                    let toks: Vec<u32> = tokens(text).iter().map(|t| intern(t, &mut vocab, &mut df)).collect();
                    let mut seen = toks.clone();
                    seen.sort_unstable();
                    seen.dedup();
                    for t in seen {
                        df[t as usize] += 1;
                    }
                    forms.push((text.clone(), toks));
                }
                Indexed { entry: e, forms }
            })
            .collect();
        let vocab_soundex = vocab.iter().map(|t| soundex(t)).collect();
        Screener { items, vocab, vocab_soundex, df, threshold }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Compare the query (token list, similarity row per query token over the vocabulary) with one form.
    fn compare(&self, q: &[String], q_soundex: &[String], sims: &[Vec<f32>], form: &[u32]) -> Cmp2 {
        if q.is_empty() || form.is_empty() {
            return Cmp2 { score: 0.0, why: String::new() };
        }
        // Greedy one-to-one alignment from the shorter side.
        let query_is_short = q.len() <= form.len();
        let (n_short, n_long) = if query_is_short { (q.len(), form.len()) } else { (form.len(), q.len()) };
        let mut used = vec![false; n_long];
        let (mut total, mut min_sig) = (0.0f64, 1.0f64);
        let mut parts = vec![];
        let mut phon_all = true;
        let mut single: Option<(bool, usize, u32)> = None;
        for si in 0..n_short {
            let mut best = (0.0f64, usize::MAX);
            for lj in 0..n_long {
                if used[lj] {
                    continue
                }
                let sc = if query_is_short { sims[si][form[lj] as usize] } else { sims[lj][form[si] as usize] } as f64;
                if sc > best.0 {
                    best = (sc, lj);
                }
            }
            let (s_text, s_sdx, w_id) = if query_is_short { (q[si].as_str(), q_soundex[si].as_str(), None) } else { (self.vocab[form[si] as usize].as_str(), self.vocab_soundex[form[si] as usize].as_str(), Some(form[si])) };
            // A fuzzy match on a significant word must be close (0.90); looser agreement is a different word.
            if best.0 < 1.0 && s_text.chars().count() >= 4 && best.0 < 0.9 {
                best = (0.0, usize::MAX);
            }
            if best.1 != usize::MAX {
                used[best.1] = true;
                let wid = if query_is_short { form[best.1] } else { w_id.unwrap() };
                let l_text = if query_is_short { self.vocab[wid as usize].as_str() } else { q[best.1].as_str() };
                let l_sdx = if query_is_short { self.vocab_soundex[wid as usize].as_str() } else { q_soundex[best.1].as_str() };
                if s_sdx != l_sdx {
                    phon_all = false;
                }
                single = Some((best.0 >= 0.9999, s_text.chars().count(), self.df[wid as usize]));
                if s_text.chars().count() >= 4 {
                    min_sig = min_sig.min(best.0);
                }
                parts.push(format!("{s_text}~{l_text} ({:.2})", best.0));
            } else {
                phon_all = false;
                min_sig = 0.0;
            }
            total += best.0;
        }
        // A single word identifies someone only when it is an exact, distinctive word: "Rosneft" or "Putin" yes,
        // "Lord", "Roberta" or a given name that merely resembles the query's, no.
        if n_short == 1 && n_long > 1 {
            match single {
                // A one-word query is a deliberate lookup of a name or brand; a one-word list entry (an alias) matching
                // part of a longer query is where given names and nicknames cause false alerts, so it must be rarer.
                Some((true, len, df)) if len >= 5 && (query_is_short || df <= 25) => {}
                _ => return Cmp2 { score: 0.0, why: "a single word is not enough".into() },
            }
        }
        let avg = total / n_short as f64;
        let coverage = 0.85 + 0.15 * (n_short as f64 / n_long as f64);
        let mut tok = avg * coverage;
        if phon_all && tok >= 0.8 {
            tok = (tok + 0.03).min(1.0);
        }
        // Whole-name similarity with tokens sorted ("Quillfeather Viktor" = "Viktor Quillfeather") and spacing
        // variants ("North Reach" = "Northreach"); only trusted when every significant token also matches.
        let whole = if min_sig >= 0.75 || tok >= self.threshold {
            let mut qs = q.to_vec();
            qs.sort();
            let mut ws: Vec<&str> = form.iter().map(|&i| self.vocab[i as usize].as_str()).collect();
            ws.sort_unstable();
            jaro_winkler(&qs.join(" "), &ws.join(" "))
        } else {
            0.0
        };
        // Spacing variants ("Al Harbi" / "Alharbi"): the same letters once spaces are removed, give or take one slip.
        let spaced = {
            let (lq, lf) = (q.iter().map(|t| t.len()).sum::<usize>(), form.iter().map(|&i| self.vocab[i as usize].len()).sum::<usize>());
            let cq: String = if lq.abs_diff(lf) <= 1 && lq >= 6 { q.concat() } else { String::new() };
            let cf: String = if cq.is_empty() { String::new() } else { form.iter().map(|&i| self.vocab[i as usize].as_str()).collect() };
            if (q.len() != form.len() || q.iter().zip(form).any(|(x, &i)| x != &self.vocab[i as usize])) && !cq.is_empty() && within_one_edit(&cq, &cf) { 0.97 } else { 0.0 }
        };
        if spaced > tok.max(whole) {
            return Cmp2 { score: spaced, why: "same name apart from spacing".into() };
        }
        if tok >= whole {
            Cmp2 { score: tok, why: format!("token match: {}{}", parts.join(", "), if phon_all { "; phonetic agreement" } else { "" }) }
        } else {
            Cmp2 { score: whole, why: "whole-name similarity".into() }
        }
    }

    pub fn screen(&self, name: &str) -> Vec<ScreenHit> {
        let q = tokens(name);
        if q.is_empty() {
            return vec![];
        }
        let q_soundex: Vec<String> = q.iter().map(|t| soundex(t)).collect();
        // Token similarity against the whole vocabulary once, instead of once per entry that contains the token.
        let sims: Vec<Vec<f32>> = q.iter().map(|qt| self.vocab.iter().map(|v| token_sim(qt, v) as f32).collect()).collect();
        let mut hits: Vec<ScreenHit> = vec![];
        for it in &self.items {
            let mut best: Option<(f64, &str, String)> = None;
            for (text, toks) in &it.forms {
                let c = self.compare(&q, &q_soundex, &sims, toks);
                if best.as_ref().is_none_or(|b| c.score > b.0) {
                    best = Some((c.score, text.as_str(), c.why));
                }
            }
            if let Some((score, form, why)) = best {
                if score >= self.threshold {
                    let why = if form == it.entry.name { why } else { format!("alias '{form}': {why}") };
                    hits.push(ScreenHit { query: name.to_string(), matched: it.entry.name.clone(), list: it.entry.list.clone(), country: it.entry.country.clone(), score: (score * 1000.0).round() / 1000.0, why });
                }
            }
        }
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.matched.cmp(&b.matched)));
        hits.truncate(10);
        hits
    }
}

/// Parse `name,aliases,list,country` rows (aliases separated by `|`). Header row optional.
pub fn parse_watchlist_csv(text: &str) -> Result<Vec<WatchEntry>, String> {
    let mut out = vec![];
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if n == 0 && cols.first().is_some_and(|c| c.eq_ignore_ascii_case("name")) {
            continue;
        }
        if cols.len() != 4 || cols[0].is_empty() {
            return Err(format!("line {}: expected name,aliases,list,country", n + 1));
        }
        out.push(WatchEntry { name: cols[0].into(), aliases: cols[1].split('|').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect(), list: cols[2].into(), country: cols[3].into() });
    }
    Ok(out)
}

/// Fictional names only. Replace with licensed lists in production.
pub fn synthetic_demo_list() -> Vec<WatchEntry> {
    let e = |n: &str, a: &[&str], c: &str| WatchEntry { name: n.into(), aliases: a.iter().map(|s| s.to_string()).collect(), list: "SYNTHETIC-DEMO".into(), country: c.into() };
    vec![
        e("Viktor Quillfeather", &["Victor Quilfeather", "V. Quillfeather"], "XA"),
        e("Marisol Dunwither", &["Marisol D. Wither"], "XB"),
        e("Northreach Holding Ltd", &["North Reach Holdings"], "XB"),
        e("Obadiah Fenwraith", &[], "XC"),
        e("Sable Meridian Trading", &["Sable Meridien Trade Co"], "XA"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jaro_winkler_reference_values() {
        // Classic published examples.
        assert!((jaro_winkler("martha", "marhta") - 0.9611).abs() < 1e-3);
        assert!((jaro_winkler("dixon", "dicksonx") - 0.8133).abs() < 1e-3);
        assert_eq!(jaro_winkler("same", "same"), 1.0);
        assert_eq!(jaro_winkler("abc", "xyz"), 0.0);
    }

    #[test]
    fn soundex_reference_values() {
        assert_eq!(soundex("Robert"), "R163");
        assert_eq!(soundex("Rupert"), "R163");
        assert_eq!(soundex("Tymczak"), "T522");
        assert_eq!(soundex("Pfister"), "P236");
    }

    #[test]
    fn finds_variants_and_ignores_strangers() {
        let s = Screener::new(synthetic_demo_list(), 0.88);
        assert_eq!(s.screen("Quillfeather, Viktor")[0].matched, "Viktor Quillfeather");
        assert_eq!(s.screen("Mr. Victor Quilfeather")[0].matched, "Viktor Quillfeather");
        assert!(!s.screen("V Quillfeather").is_empty(), "initial + surname");
        assert_eq!(s.screen("North Reach Holdings Limited")[0].matched, "Northreach Holding Ltd");
        assert!(s.screen("Joan Whitfield").is_empty());
        assert!(s.screen("Viktor Bergstrom").is_empty(), "shared first name alone must not hit");
    }

    #[test]
    fn csv_parse_and_errors() {
        let ok = parse_watchlist_csv("name,aliases,list,country\nA B,A. B|AB,L1,XA\n").unwrap();
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0].aliases, ["A. B", "AB"]);
        assert!(parse_watchlist_csv("only,two\n").is_err());
    }

    fn list(rows: &[(&str, &[&str])]) -> Screener {
        Screener::new(rows.iter().map(|(n, a)| WatchEntry { name: n.to_string(), aliases: a.iter().map(|x| x.to_string()).collect(), list: "T".into(), country: String::new() }).collect(), 0.88)
    }

    #[test]
    fn one_word_aliases_do_not_flag_unrelated_people() {
        let s = list(&[("Magomed Daudov", &["The Lord"]), ("Adrian Aguayo", &["Roberta"]), ("Yazud Sufaat", &["Joe"]), ("Hawk Industries", &["Victory"])]);
        for innocent in ["Lord Northbrook", "Robert McCartney", "Joe Courtney", "Victor Snyder", "Ernie Ross"] {
            assert!(s.screen(innocent).is_empty(), "{innocent}");
        }
        // A real name containing the same word still hits.
        assert_eq!(s.screen("Magomed Daudov")[0].matched, "Magomed Daudov");
    }

    #[test]
    fn distinctive_one_word_queries_and_short_token_typos_still_match() {
        let s = list(&[("Sberbank of Russia", &[]), ("Zunyi Wei Trading", &[]), ("Putin", &[])]);
        assert_eq!(s.screen("Sberbank")[0].matched, "Sberbank of Russia");
        assert_eq!(s.screen("Zunyi WI Trading")[0].matched, "Zunyi Wei Trading", "one slip in a short token");
        assert_eq!(s.screen("Vladimir Putin")[0].matched, "Putin", "a distinctive one-word alias inside a longer name");
        assert!(s.screen("Zunyi Foo Trading").is_empty());
    }

    #[test]
    fn spacing_variants_match_only_when_every_significant_word_does() {
        let s = list(&[("Al Harbi Trading", &[])]);
        assert!(!s.screen("Alharbi Trading").is_empty());
        assert!(s.screen("Alharbi Shipping").is_empty());
    }
}


pub use reef_types::fmt_ts;

/// Content-binding digest (HMAC-SHA256 with a fixed domain key). Binds an approval to the exact rule
/// text that was reviewed; it is a tamper check for governance, not a secrecy mechanism.
pub fn digest(bytes: &[u8]) -> String {
    nexgraph::crypto::hmac_sha256(b"reefwatch/content-digest/v1", bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Constant-time byte comparison for bearer tokens.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timestamps() {
        assert_eq!(fmt_ts(0), "1970-01-01 00:00");
        assert_eq!(fmt_ts(1_700_000_000), "2023-11-14 22:13");
        assert_eq!(fmt_ts(951_782_400), "2000-02-29 00:00");
    }
    #[test]
    fn digest_and_ct() {
        assert_eq!(digest(b"a"), digest(b"a"));
        assert_ne!(digest(b"a"), digest(b"b"));
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}

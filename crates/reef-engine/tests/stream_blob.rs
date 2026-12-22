//! Offline tests for the outbox, stream ingest, and object-storage features (no brokers needed).
use reef_engine::store::{Blobs, MemBlobs, MemStore, Outbox};
use reef_engine::{Actor, Engine, EngineError};
use reef_types::*;
use std::sync::Arc;

fn who(role: Role) -> Actor {
    Actor { name: "tester".into(), role }
}
fn tmp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("reef-sb-{tag}-{}-{:?}", std::process::id(), std::time::Instant::now()));
    std::fs::create_dir_all(&d).unwrap();
    d
}
fn wire(id: &str, acct: &str, ts: i64) -> Txn {
    Txn { id: id.into(), ts, account: acct.into(), counterparty: "Overseas Ltd".into(), counterparty_country: "XA".into(), amount_minor: 500_000, currency: "USD".into(), direction: Direction::Out, channel: Channel::Wire, memo: String::new(), attributes: Default::default() }
}
fn with_events() -> (Engine, reef_engine::store::MemOutbox) {
    let st = MemStore::new();
    let ob = st.outbox();
    let mut e = reef_engine::open_with_store(tmp("ev"), Box::new(st)).unwrap();
    e.enable_events("reef.");
    (e, ob)
}

#[test]
fn engine_records_events_in_order_and_the_outbox_acknowledges() {
    let (mut e, ob) = with_events();
    let d = e.ingest(wire("a1", "ACC-1", 1_000_000)).unwrap();
    assert!(!d.alerts.is_empty());
    let ev = ob.pending(100).unwrap();
    let kinds: Vec<_> = ev.iter().map(|x| (x.topic.as_str(), x.payload["type"].as_str().unwrap().to_string())).collect();
    assert!(kinds.contains(&("reef.alerts", "alert.raised".to_string())), "{kinds:?}");
    assert!(ev.windows(2).all(|w| w[0].seq < w[1].seq), "sequence numbers must increase");
    assert_eq!(ev[0].payload["id"].as_u64().unwrap(), ev[0].seq);
    let alert = ev.iter().find(|x| x.payload["type"] == "alert.raised").unwrap();
    assert_eq!(alert.key, "ACC-1");
    assert_eq!(alert.payload["data"]["account"], "ACC-1");
    let last = ev.last().unwrap().seq;
    ob.ack(last).unwrap();
    assert!(ob.pending(100).unwrap().is_empty());
    e.ingest(wire("a2", "ACC-2", 1_000_100)).unwrap();
    assert!(ob.pending(100).unwrap()[0].seq > last, "sequence numbers are never reused");
}

#[test]
fn events_are_off_unless_enabled() {
    let st = MemStore::new();
    let ob = st.outbox();
    let mut e = reef_engine::open_with_store(tmp("off"), Box::new(st)).unwrap();
    e.ingest(wire("x1", "ACC-X", 1_000_000)).unwrap();
    assert!(ob.pending(10).unwrap().is_empty());
}

#[test]
fn stream_ingest_records_offsets_skips_duplicates_and_dead_letters_bad_input() {
    let (mut e, ob) = with_events();
    let good = serde_json::to_vec(&wire("s1", "ACC-S", 2_000_000)).unwrap();
    let dup = good.clone();
    let batch = serde_json::to_vec(&vec![wire("s2", "ACC-S2", 2_000_100), wire("s3", "ACC-S3", 2_000_200)]).unwrap();
    let mut bad_txn = wire("s4", "ACC-S4", 2_000_300);
    bad_txn.amount_minor = -5;
    let msgs = vec![
        reef_engine::engine::StreamMsg { offset: 10, value: good },
        reef_engine::engine::StreamMsg { offset: 11, value: b"{not json".to_vec() },
        reef_engine::engine::StreamMsg { offset: 12, value: dup },
        reef_engine::engine::StreamMsg { offset: 13, value: batch },
        reef_engine::engine::StreamMsg { offset: 14, value: serde_json::to_vec(&bad_txn).unwrap() },
    ];
    let out = e.ingest_stream("reef.txns", 0, &msgs).unwrap();
    assert_eq!((out.ingested, out.duplicates, out.next_offset), (3, 1, 15));
    assert_eq!(out.rejected, 2, "one unparseable message and one invalid transaction are rejected");
    assert_eq!(e.stream_offset("reef.txns", 0), Some(15));
    assert_eq!(e.stream_offset("reef.txns", 1), None);
    let dlq: Vec<_> = ob.pending(1000).unwrap().into_iter().filter(|x| x.topic == "reef.txns.dlq").collect();
    assert_eq!(dlq.len(), 2, "one unparseable message and one invalid transaction");
    assert!(dlq.iter().any(|x| x.payload["data"]["source"]["offset"] == 11));
    assert!(dlq.iter().any(|x| x.payload["data"]["source"]["offset"] == 14));
    // Redelivering the same range changes nothing but the duplicate counter.
    let again = e.ingest_stream("reef.txns", 0, &msgs[..1]).unwrap();
    assert_eq!((again.ingested, again.duplicates), (0, 1));
}

#[test]
fn stream_offsets_and_events_survive_a_restart_on_the_file_backend() {
    let dir = tmp("restart");
    {
        let mut e = reef_engine::open(&dir).unwrap();
        e.enable_events("reef.");
        let m = [reef_engine::engine::StreamMsg { offset: 0, value: serde_json::to_vec(&wire("r1", "ACC-R", 3_000_000)).unwrap() }];
        e.ingest_stream("reef.txns", 2, &m).unwrap();
    }
    let ob = reef_engine::store::FileOutbox::new(&dir);
    let before = ob.pending(100).unwrap();
    assert!(!before.is_empty());
    let mut e = reef_engine::open(&dir).unwrap();
    e.enable_events("reef.");
    assert_eq!(e.stream_offset("reef.txns", 2), Some(1));
    let m = [reef_engine::engine::StreamMsg { offset: 0, value: serde_json::to_vec(&wire("r1", "ACC-R", 3_000_000)).unwrap() }];
    assert_eq!(e.ingest_stream("reef.txns", 2, &m).unwrap().duplicates, 1);
    e.ingest(wire("r2", "ACC-R2", 3_000_100)).unwrap();
    let after = ob.pending(100).unwrap();
    assert!(after.len() > before.len());
    let mut seqs: Vec<_> = after.iter().map(|x| x.seq).collect();
    let n = seqs.len();
    seqs.dedup();
    assert_eq!(seqs.len(), n, "no sequence number may repeat across a restart");
    ob.ack(before.last().unwrap().seq).unwrap();
    assert_eq!(ob.pending(100).unwrap().len(), after.len() - before.len());
}

fn case_engine() -> (Engine, Arc<MemBlobs>, u64) {
    let mut e = reef_engine::in_memory().unwrap();
    let blobs = Arc::new(MemBlobs::new());
    e.set_blobs(blobs.clone());
    let d = e.ingest(wire("c1", "ACC-C", 4_000_000)).unwrap();
    let c = e.open_case(&[d.alerts[0].id], &who(Role::Analyst)).unwrap();
    (e, blobs, c.id)
}

#[test]
fn evidence_is_hashed_stored_audited_and_verified_on_download() {
    let (mut e, blobs, cid) = case_engine();
    let analyst = who(Role::Analyst);
    let c = e.add_evidence(cid, &analyst, "invoice 1.pdf", "application/pdf", b"%PDF-1.4 hello").unwrap();
    let f = &c.evidence[0];
    assert_eq!(f.size, 14);
    assert_eq!(f.sha256.len(), 64);
    assert!(f.key.starts_with(&format!("evidence/case-{cid}/")));
    assert!(blobs.get(&f.key).unwrap().is_some());
    let (_, bytes) = e.evidence_bytes(cid, 0, &analyst).unwrap();
    assert_eq!(bytes, b"%PDF-1.4 hello");
    assert!(e.audit_tail(50).iter().any(|r| r.event == "evidence.add" && r.detail.contains(&f.sha256)), "hash must be in the audit chain");
    // Same bytes twice, disallowed type, hostile names, empty and oversized files.
    assert!(matches!(e.add_evidence(cid, &analyst, "again.pdf", "application/pdf", b"%PDF-1.4 hello"), Err(EngineError::Conflict(_))));
    assert!(matches!(e.add_evidence(cid, &analyst, "x.exe", "application/x-msdownload", b"MZ"), Err(EngineError::Invalid(_))));
    for bad in ["../etc/passwd", "a/b.pdf", ".hidden", "", "q\"uote.pdf"] {
        assert!(matches!(e.add_evidence(cid, &analyst, bad, "application/pdf", b"data"), Err(EngineError::Invalid(_))), "{bad}");
    }
    assert!(matches!(e.add_evidence(cid, &analyst, "e.pdf", "application/pdf", b""), Err(EngineError::Invalid(_))));
    assert!(matches!(e.add_evidence(cid, &analyst, "big.pdf", "application/pdf", &vec![0u8; reef_engine::engine::MAX_EVIDENCE + 1]), Err(EngineError::Invalid(_))));
    assert!(matches!(e.add_evidence(999, &analyst, "n.pdf", "application/pdf", b"x"), Err(EngineError::NotFound(_))));
    // Someone swaps the object in the bucket: download must refuse and the audit chain must say so.
    blobs.tamper(&f.key, b"%PDF-1.4 FORGED");
    match e.evidence_bytes(cid, 0, &analyst) {
        Err(EngineError::Conflict(m)) => assert!(m.contains("no longer matches"), "{m}"),
        other => panic!("tampered file was served: {:?}", other.map(|x| x.1)),
    }
    assert!(e.audit_tail(50).iter().any(|r| r.event == "evidence.integrity_failure"));
}

#[test]
fn evidence_needs_object_storage_and_exports_need_the_right_role() {
    let mut e = reef_engine::in_memory().unwrap();
    let d = e.ingest(wire("n1", "ACC-N", 5_000_000)).unwrap();
    let c = e.open_case(&[d.alerts[0].id], &who(Role::Analyst)).unwrap();
    assert!(matches!(e.add_evidence(c.id, &who(Role::Analyst), "a.txt", "text/plain", b"x"), Err(EngineError::Conflict(m)) if m.contains("not configured")));
    let (mut e, _b, cid) = case_engine();
    assert!(matches!(e.export_case(cid, &who(Role::Analyst)), Err(EngineError::Forbidden(_))));
    assert!(matches!(e.archive_audit(&who(Role::Officer)), Err(EngineError::Forbidden(_))));
}

#[test]
fn case_export_and_audit_archive_land_in_storage_with_matching_hashes() {
    let (mut e, blobs, cid) = case_engine();
    e.add_evidence(cid, &who(Role::Analyst), "note.txt", "text/plain", b"call transcript").unwrap();
    let r = e.export_case(cid, &who(Role::Officer)).unwrap();
    let text = String::from_utf8(blobs.get(&r.key).unwrap().unwrap()).unwrap();
    assert!(text.contains(&format!("# Case {cid}")) && text.contains("note.txt") && text.contains("ACC-C"), "{text}");
    use sha2::{Digest, Sha256};
    let want: String = Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(r.sha256, want, "the recorded hash must be a plain SHA-256 of the stored bytes");
    let a = e.archive_audit(&who(Role::Admin)).unwrap();
    let body = String::from_utf8(blobs.get(&a.key).unwrap().unwrap()).unwrap();
    let last = body.lines().last().unwrap();
    assert!(last.contains("\"intact\":true"), "{last}");
    assert!(body.contains("evidence.add") && body.contains("case.export"));
    assert!(e.list_archive("exports/").unwrap().iter().any(|(k, _)| *k == r.key));
}

#[test]
fn http_evidence_upload_download_and_limits() {
    use reef_engine::api::{dispatch, ApiConfig, Headers};
    let (e, _b, cid) = case_engine();
    let eng = std::sync::Mutex::new(e);
    let cfg = ApiConfig { tokens: vec![], dev: true, ui_dir: None, reads: None, read_only: false, stream: None };
    let hdr = |role: &'static str| Headers { authorization: None, dev_actor: Some("jane"), dev_role: Some(role) };
    let url = format!("/api/cases/{cid}/evidence?name=wire%20receipt.pdf&type=application%2Fpdf");
    let r = dispatch(&eng, &cfg, "POST", &url, &hdr("analyst"), b"%PDF-1.4 receipt");
    assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
    // Larger than the normal 1 MiB body cap but under the evidence cap: accepted.
    let big = vec![b'a'; 2 << 20];
    let url2 = format!("/api/cases/{cid}/evidence?name=big.txt&type=text%2Fplain");
    assert_eq!(dispatch(&eng, &cfg, "POST", &url2, &hdr("analyst"), &big).status, 201);
    // Other routes keep the 1 MiB cap.
    assert_eq!(dispatch(&eng, &cfg, "POST", "/api/screen", &hdr("analyst"), &big).status, 413);
    let g = dispatch(&eng, &cfg, "GET", &format!("/api/cases/{cid}/evidence/0"), &hdr("analyst"), b"");
    assert_eq!((g.status, g.ctype), (200, "application/pdf"));
    assert_eq!(g.body, b"%PDF-1.4 receipt");
    assert!(g.extra.iter().any(|(k, v)| *k == "Content-Disposition" && v == "attachment; filename=\"wire receipt.pdf\""), "{:?}", g.extra);
    assert!(g.extra.iter().any(|(k, v)| *k == "X-Evidence-SHA256" && v.len() == 64));
    assert_eq!(dispatch(&eng, &cfg, "GET", &format!("/api/cases/{cid}/evidence/9"), &hdr("analyst"), b"").status, 404);
    assert_eq!(dispatch(&eng, &cfg, "POST", &format!("/api/cases/{cid}/evidence?name=x.pdf"), &hdr("analyst"), b"x").status, 400, "type is required");
    assert_eq!(dispatch(&eng, &cfg, "POST", &format!("/api/cases/{cid}/export"), &hdr("analyst"), b"").status, 403);
    assert_eq!(dispatch(&eng, &cfg, "POST", &format!("/api/cases/{cid}/export"), &hdr("officer"), b"").status, 201);
    assert_eq!(dispatch(&eng, &cfg, "GET", "/api/archive?prefix=exports/", &hdr("analyst"), b"").status, 403);
    assert_eq!(dispatch(&eng, &cfg, "GET", "/api/archive?prefix=exports/", &hdr("officer"), b"").status, 200);
    assert_eq!(dispatch(&eng, &cfg, "GET", "/api/stream/status", &hdr("officer"), b"").status, 404, "not configured");
}

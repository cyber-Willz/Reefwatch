//! Glue between the Kafka consumer and the engine (feature `kafka`).
use crate::engine::{Engine, StreamMsg};
use reef_stream::{IngestSink, Progress};
use std::sync::{Arc, Mutex};

/// The engine, as the consumer sees it. Each fetched batch takes the engine lock once.
pub struct EngineSink(pub Arc<Mutex<Engine>>);

impl IngestSink for EngineSink {
    fn offset(&self, topic: &str, partition: i32) -> Option<i64> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).stream_offset(topic, partition)
    }

    fn ingest(&self, topic: &str, partition: i32, msgs: Vec<(i64, Vec<u8>)>) -> Result<Progress, String> {
        let msgs: Vec<StreamMsg> = msgs.into_iter().map(|(offset, value)| StreamMsg { offset, value }).collect();
        let o = self.0.lock().unwrap_or_else(|p| p.into_inner()).ingest_stream(topic, partition, &msgs).map_err(|e| e.to_string())?;
        Ok(Progress { next_offset: o.next_offset, ingested: o.ingested, duplicates: o.duplicates, rejected: o.rejected })
    }
}

/// Consumes the findings topic produced by analytics workers.
pub struct FindingsSink(pub Arc<Mutex<Engine>>);

impl IngestSink for FindingsSink {
    fn offset(&self, topic: &str, partition: i32) -> Option<i64> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).stream_offset(topic, partition)
    }

    fn ingest(&self, topic: &str, partition: i32, msgs: Vec<(i64, Vec<u8>)>) -> Result<Progress, String> {
        let msgs: Vec<StreamMsg> = msgs.into_iter().map(|(offset, value)| StreamMsg { offset, value }).collect();
        let o = self.0.lock().unwrap_or_else(|p| p.into_inner()).ingest_findings(topic, partition, &msgs).map_err(|e| e.to_string())?;
        Ok(Progress { next_offset: o.next_offset, ingested: o.ingested, duplicates: o.duplicates, rejected: o.rejected })
    }
}

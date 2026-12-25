//! 관리 API 변경 감사 로그(NDJSON, ARCHITECTURE.md §3.11). 시크릿·토큰·해시는 절대 기록하지 않는다.

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminAuditRecord {
    pub timestamp: String,
    pub action: String,
    pub target_kind: String,
    pub target_name: String,
    pub result: String,
}

pub trait AdminAuditSink: Send + Sync {
    fn record(&self, entry: AdminAuditRecord);
}

pub struct StdoutAudit;

impl AdminAuditSink for StdoutAudit {
    fn record(&self, entry: AdminAuditRecord) {
        if let Ok(line) = serde_json::to_string(&entry) {
            println!("{line}");
        }
    }
}

#[derive(Default)]
pub struct MemoryAudit {
    lines: Mutex<Vec<String>>,
}

impl MemoryAudit {
    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

impl AdminAuditSink for MemoryAudit {
    fn record(&self, entry: AdminAuditRecord) {
        if let Ok(line) = serde_json::to_string(&entry) {
            self.lines.lock().unwrap().push(line);
        }
    }
}

pub fn emit_audit(
    sink: &Arc<dyn AdminAuditSink>,
    unix_ms: u64,
    action: &str,
    target_kind: &str,
    target_name: &str,
    result: &str,
) {
    let ts = OffsetDateTime::from_unix_timestamp((unix_ms / 1000) as i64)
        .unwrap_or(OffsetDateTime::UNIX_EPOCH)
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into());
    sink.record(AdminAuditRecord {
        timestamp: ts,
        action: action.to_string(),
        target_kind: target_kind.to_string(),
        target_name: target_name.to_string(),
        result: result.to_string(),
    });
}

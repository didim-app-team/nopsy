//! 감사 로그(`AuditRecord`, ARCHITECTURE.md §3.4). 원문 텍스트·시크릿·이미지 데이터는 어떤 필드에도 담지 않는다
//! (ID·열거형·수치·스캐너 이름만).

use std::io::Write;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use nopsy_common::{GuardrailAction, RoutingInfo, Usage};
use serde::Serialize;

use crate::ollama::now_rfc3339;

#[derive(Debug, Serialize, PartialEq)]
pub struct GuardrailAudit {
    pub input_action: &'static str,
    pub output_action: &'static str,
    pub triggered_scanners: Vec<String>,
    pub ml_injection_score: Option<f32>,
    pub scan_latency_us: u64,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct MetricsAudit {
    pub ttft_ms: Option<u64>,
    pub total_latency_ms: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct AuditRecord {
    pub timestamp: String,
    pub request_id: String,
    pub tenant_id: String,
    pub key_id: String,
    pub protocol: &'static str,
    pub task: &'static str,
    pub model_alias: String,
    pub cache_status: String,
    pub guardrail: GuardrailAudit,
    pub routing: RoutingInfo,
    pub metrics: MetricsAudit,
}

pub trait AuditSink: Send + Sync {
    /// `false`이면 호출 측이 레코드 구성을 건너뛴다.
    fn enabled(&self) -> bool {
        true
    }
    fn write(&self, rec: &AuditRecord);
}

pub struct NoopAudit;

impl AuditSink for NoopAudit {
    fn enabled(&self) -> bool {
        false
    }
    fn write(&self, _: &AuditRecord) {}
}

/// NDJSON 한 줄씩 쓰는 싱크(파일·stdout).
pub struct WriterAudit<W: Write + Send>(Mutex<W>);

impl<W: Write + Send> WriterAudit<W> {
    pub fn new(w: W) -> Self {
        Self(Mutex::new(w))
    }
}

impl<W: Write + Send> AuditSink for WriterAudit<W> {
    fn write(&self, rec: &AuditRecord) {
        let Ok(mut line) = serde_json::to_string(rec) else {
            return;
        };
        line.push('\n');
        let mut w = self.0.lock().unwrap();
        let _ = w.write_all(line.as_bytes()).and_then(|()| w.flush());
    }
}

/// `-`는 stdout, 그 외는 추가 모드 파일.
pub fn sink_from_path(path: &str) -> std::io::Result<Arc<dyn AuditSink>> {
    if path == "-" {
        return Ok(Arc::new(WriterAudit::new(std::io::stdout())));
    }
    let f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    Ok(Arc::new(WriterAudit::new(f)))
}

/// 테스트·진단용 메모리 싱크.
#[derive(Default)]
pub struct MemoryAudit(pub Mutex<Vec<serde_json::Value>>);

impl AuditSink for MemoryAudit {
    fn write(&self, rec: &AuditRecord) {
        self.0.lock().unwrap().push(serde_json::to_value(rec).unwrap());
    }
}

/// 출력 검사 판정을 응답 경로(스트림·비스트림)에서 감사 컨텍스트로 전달하는 공유 핸들. 더 강한 판정만 남는다.
#[derive(Clone, Default)]
pub struct SharedAction(Arc<AtomicU8>);

fn code(a: GuardrailAction) -> u8 {
    match a {
        GuardrailAction::Allow => 0,
        GuardrailAction::Redacted => 1,
        GuardrailAction::Blocked => 2,
    }
}

impl SharedAction {
    pub fn merge(&self, a: GuardrailAction) {
        self.0.fetch_max(code(a), Ordering::SeqCst);
    }

    pub fn get(&self) -> GuardrailAction {
        match self.0.load(Ordering::SeqCst) {
            0 => GuardrailAction::Allow,
            1 => GuardrailAction::Redacted,
            _ => GuardrailAction::Blocked,
        }
    }
}

/// 요청 시작 시 채워 두고 요청 종료(`Obs`)에서 완성해 기록하는 감사 초안.
pub struct AuditCtx {
    pub sink: Arc<dyn AuditSink>,
    pub request_id: String,
    pub key_id: String,
    pub model_alias: String,
    pub input_action: GuardrailAction,
    pub output_action: SharedAction,
    pub triggered: Vec<String>,
    pub ml_score: Option<f32>,
    pub scan_latency_us: u64,
    pub routing: RoutingInfo,
}

/// `Obs`가 종료 시점에 넘겨주는 값.
pub struct Finish<'a> {
    pub tenant_id: &'a str,
    pub protocol: &'static str,
    pub task: &'static str,
    pub cache_status: &'a str,
    pub ttft_ms: Option<u64>,
    pub total_latency_ms: u64,
    pub usage: Option<Usage>,
}

impl AuditCtx {
    pub fn emit(self, f: Finish<'_>) {
        let usage = f.usage.unwrap_or_default();
        self.sink.write(&AuditRecord {
            timestamp: now_rfc3339(),
            request_id: self.request_id,
            tenant_id: f.tenant_id.to_string(),
            key_id: self.key_id,
            protocol: f.protocol,
            task: f.task,
            model_alias: self.model_alias,
            cache_status: f.cache_status.to_string(),
            guardrail: GuardrailAudit {
                input_action: self.input_action.as_str(),
                output_action: self.output_action.get().as_str(),
                triggered_scanners: self.triggered,
                ml_injection_score: self.ml_score,
                scan_latency_us: self.scan_latency_us,
            },
            routing: self.routing,
            metrics: MetricsAudit {
                ttft_ms: f.ttft_ms,
                total_latency_ms: f.total_latency_ms,
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_action_keeps_the_strongest_verdict() {
        let a = SharedAction::default();
        assert_eq!(a.get(), GuardrailAction::Allow);
        a.merge(GuardrailAction::Redacted);
        a.merge(GuardrailAction::Allow);
        assert_eq!(a.get(), GuardrailAction::Redacted);
        a.merge(GuardrailAction::Blocked);
        a.merge(GuardrailAction::Redacted);
        assert_eq!(a.get(), GuardrailAction::Blocked);
    }

    #[test]
    fn writer_sink_emits_one_json_line_per_record() {
        let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        struct W(Arc<Mutex<Vec<u8>>>);
        impl Write for W {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let sink = WriterAudit::new(W(buf.clone()));
        let ctx = AuditCtx {
            sink: Arc::new(MemoryAudit::default()),
            request_id: "r".into(),
            key_id: "k".into(),
            model_alias: "m".into(),
            input_action: GuardrailAction::Redacted,
            output_action: SharedAction::default(),
            triggered: vec!["pii_email".into()],
            ml_score: Some(0.04),
            scan_latency_us: 10,
            routing: RoutingInfo::default(),
        };
        let rec = AuditRecord {
            timestamp: "t".into(),
            request_id: ctx.request_id,
            tenant_id: "ten".into(),
            key_id: ctx.key_id,
            protocol: "openai_chat",
            task: "chat",
            model_alias: ctx.model_alias,
            cache_status: "MISS".into(),
            guardrail: GuardrailAudit {
                input_action: "REDACTED",
                output_action: "ALLOW",
                triggered_scanners: ctx.triggered,
                ml_injection_score: ctx.ml_score,
                scan_latency_us: 10,
            },
            routing: RoutingInfo::default(),
            metrics: MetricsAudit {
                ttft_ms: None,
                total_latency_ms: 1,
                prompt_tokens: 2,
                completion_tokens: 3,
            },
        };
        sink.write(&rec);
        sink.write(&rec);
        let out = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2);
        let v: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(v["guardrail"]["triggered_scanners"][0], "pii_email");
        assert_eq!(v["metrics"]["completion_tokens"], 3);
    }
}

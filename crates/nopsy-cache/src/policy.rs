//! 캐시 BYPASS 판정과 Exact 키 생성 (ARCHITECTURE.md §3.3).

use http::{HeaderMap, header};
use nopsy_common::{CanonicalRequest, GuardrailAction, Modality, Protocol, Task};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::CacheSettings;

/// 캐시 정책 프로파일.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheProfile {
    #[default]
    Nopsy,
    Aura,
}

/// 캐시 네임스페이스에 쓰는 키 정보. `VirtualKey`를 받지 않는다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheSubject {
    pub tenant_id: String,
    pub guard_policy_id: Option<String>,
    pub semantic_cache_enabled: bool,
}

/// 캐시 조회·적재 대상 요청의 키 정보.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub key: String,
    /// L3 시맨틱 조회 대상이면 질의 정보.
    pub semantic: Option<SemanticQuery>,
}

/// L3 조회용 질의: `ns`(= SHA256(exact 네임스페이스 || 샘플링 파라미터 || stream))로 격리하고 `text`를 임베딩한다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticQuery {
    pub ns: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// 캐시를 쓰지 않는다. 값은 사유(로그·테스트용).
    Bypass(&'static str),
    Eligible(Plan),
}

pub struct Ctx<'a> {
    pub settings: &'a CacheSettings,
    pub subject: &'a CacheSubject,
    pub headers: &'a HeaderMap,
    pub req: &'a CanonicalRequest,
    /// 업스트림으로 보낼 본문(입력 가드레일 적용 후).
    pub body: &'a Value,
    pub guardrail: GuardrailAction,
    /// 1순위가 아닌 모델로 건너뛴 횟수.
    pub fallback_hops: u32,
}

/// 키 계산에서 제외하는 필드(별칭은 네임스페이스, `tools`는 `tools_schema_hash`, 나머지는 출력과 무관).
const EXCLUDED_PARAMS: [&str; 7] = [
    "model",
    "messages",
    "tools",
    "stream",
    "stream_options",
    "user",
    "metadata",
];

fn sha_hex(parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            h.update([0u8]);
        }
        h.update(p);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn norm_text(s: &str) -> String {
    s.replace("\r\n", "\n").trim().to_string()
}

fn norm_content(c: &Value) -> Value {
    match c {
        Value::String(s) => Value::String(norm_text(s)),
        Value::Array(parts) => {
            let norm: Vec<Value> = parts.iter().map(norm_content).collect();
            // 텍스트 파트 하나뿐인 배열은 문자열 콘텐츠와 동치.
            if let [Value::Object(o)] = norm.as_slice()
                && o.len() == 2
                && o.get("type").and_then(Value::as_str) == Some("text")
                && let Some(Value::String(t)) = o.get("text")
            {
                return Value::String(t.clone());
            }
            Value::Array(norm)
        }
        Value::Object(o) if o.get("type").and_then(Value::as_str) == Some("text") => {
            let mut o = o.clone();
            if let Some(Value::String(t)) = o.get("text") {
                let t = norm_text(t);
                o.insert("text".into(), Value::String(t));
            }
            Value::Object(o)
        }
        other => other.clone(),
    }
}

fn normalized_messages(body: &Value) -> Vec<Value> {
    body.get("messages")
        .and_then(Value::as_array)
        .map(|ms| {
            ms.iter()
                .map(|m| {
                    let mut m = m.clone();
                    if let Some(o) = m.as_object_mut()
                        && let Some(c) = o.get("content")
                    {
                        let c = norm_content(c);
                        o.insert("content".into(), c);
                    }
                    m
                })
                .collect()
        })
        .unwrap_or_default()
}

fn system_prompt(msgs: &[Value]) -> String {
    msgs.iter()
        .take_while(|m| matches!(m["role"].as_str(), Some("system" | "developer")))
        .map(|m| m["content"].to_string())
        .collect::<Vec<_>>()
        .join("\0")
}

fn namespace_hash(ctx: &Ctx, system: &str, tools: &str) -> String {
    let guard_version = format!(
        "{}@{}",
        ctx.subject.guard_policy_id.as_deref().unwrap_or_default(),
        ctx.settings.guard_policy_version
    );
    sha_hex(&[
        ctx.subject.tenant_id.as_bytes(),
        ctx.req.task.as_str().as_bytes(),
        ctx.req.model.as_bytes(),
        system.as_bytes(),
        tools.as_bytes(),
        guard_version.as_bytes(),
    ])
}

fn embedding_inputs(body: &Value) -> Option<Vec<String>> {
    match body.get("input")? {
        Value::String(s) => Some(vec![norm_text(s)]),
        Value::Array(a) => a.iter().map(|v| v.as_str().map(norm_text)).collect(),
        _ => None,
    }
}

fn no_cache_header(headers: &HeaderMap) -> bool {
    headers.get_all(header::CACHE_CONTROL).iter().any(|v| {
        v.to_str().is_ok_and(|v| {
            v.split(',')
                .any(|d| matches!(d.trim().to_ascii_lowercase().as_str(), "no-cache" | "no-store"))
        })
    })
}

/// L3 적용 범위(ARCHITECTURE §3.3): 활성 키의 텍스트 전용 싱글턴 `chat`(`tool_choice` 없음/`none`).
fn semantic_query(ctx: &Ctx, msgs: &[Value], ns: &str, params: &str, stream: &[u8]) -> Option<SemanticQuery> {
    if !ctx.subject.semantic_cache_enabled {
        return None;
    }
    if !ctx.body.get("tool_choice").is_none_or(|t| t.is_null() || t == "none") {
        return None;
    }
    let mut user = None;
    for m in msgs {
        match m["role"].as_str()? {
            "system" | "developer" => {}
            "user" if user.is_none() => user = Some(m["content"].as_str()?.to_string()),
            _ => return None,
        }
    }
    let text = user.filter(|t| !t.is_empty())?;
    Some(SemanticQuery {
        ns: sha_hex(&[ns.as_bytes(), params.as_bytes(), stream]),
        text,
    })
}

pub fn decide(ctx: &Ctx) -> Decision {
    use Decision::Bypass;
    if ctx.guardrail != GuardrailAction::Allow {
        return Bypass("guardrail");
    }
    if no_cache_header(ctx.headers) {
        return Bypass("cache_control");
    }
    // 프로파일 `aura`는 현행 exact-match만 본다. nopsy BYPASS(모달리티·temperature 생략)는 적용하지 않는다.
    if ctx.settings.profile == CacheProfile::Aura {
        return decide_aura(ctx);
    }
    if ctx.req.protocol != Protocol::OpenAiChat && ctx.req.protocol != Protocol::OpenAiEmbeddings {
        return Bypass("protocol");
    }
    if !matches!(ctx.req.task, Task::Chat | Task::Embedding) {
        return Bypass("task");
    }
    if ctx.req.input_modalities.iter().any(|m| *m != Modality::Text) {
        return Bypass("modality");
    }
    if ctx.fallback_hops > 0 {
        return Bypass("fallback");
    }
    let mut semantic = None;
    let key = match ctx.req.task {
        Task::Chat => {
            // 미지정은 서버 기본값(비결정)으로 본다.
            match ctx.body.get("temperature").and_then(Value::as_f64) {
                Some(t) if t <= ctx.settings.cache_max_temperature => {}
                _ => return Bypass("temperature"),
            }
            let msgs = normalized_messages(ctx.body);
            let tools = ctx
                .body
                .get("tools")
                .filter(|t| !t.is_null())
                .map(|t| sha_hex(&[t.to_string().as_bytes()]))
                .unwrap_or_default();
            let ns = namespace_hash(ctx, &system_prompt(&msgs), &tools);
            let params: Map<String, Value> = ctx
                .body
                .as_object()
                .map(|o| {
                    o.iter()
                        .filter(|(k, _)| !EXCLUDED_PARAMS.contains(&k.as_str()))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect()
                })
                .unwrap_or_default();
            let params_json = Value::Object(params).to_string();
            let stream_tag: &[u8] = if ctx.req.stream { b"stream" } else { b"plain" };
            semantic = semantic_query(ctx, &msgs, &ns, &params_json, stream_tag);
            let digest = sha_hex(&[
                Value::Array(msgs).to_string().as_bytes(),
                params_json.as_bytes(),
                stream_tag,
            ]);
            format!("nopsy:cache:v1:{ns}:{digest}")
        }
        _ => {
            let Some(inputs) = embedding_inputs(ctx.body) else {
                return Bypass("non_text_input");
            };
            let ns = namespace_hash(ctx, "", "");
            let format = ctx
                .body
                .get("encoding_format")
                .and_then(Value::as_str)
                .unwrap_or("float");
            let dims = ctx.body.get("dimensions").map(Value::to_string).unwrap_or_default();
            let digest = sha_hex(&[
                serde_json::to_string(&inputs).unwrap_or_default().as_bytes(),
                format.as_bytes(),
                dims.as_bytes(),
            ]);
            format!("nopsy:cache:v1:{ns}:{digest}")
        }
    };
    Decision::Eligible(Plan { key, semantic })
}

/// Aura 현행 exact-match: `temperature` 생략 캐시, Fallback 저장, stream은 키에 없음, 모델은 해석된 이름.
fn decide_aura(ctx: &Ctx) -> Decision {
    use Decision::Bypass;
    if ctx.req.task != Task::Chat {
        return Bypass("task");
    }
    let Some(messages) = ctx.body.get("messages").and_then(Value::as_array) else {
        return Bypass("messages");
    };
    let settings = ["tools", "tool_choice", "max_tokens", "temperature"].map(|k| ctx.body.get(k));
    let mut hasher = Sha256::new();
    serde_json::to_writer(
        &mut hasher,
        &(&ctx.subject.tenant_id, &ctx.req.model, messages, settings),
    )
    .expect("hashing cannot fail");
    let key = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Decision::Eligible(Plan { key, semantic: None })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use http::HeaderValue;
    use nopsy_common::{Modality, Protocol, Task};
    use serde_json::json;

    use super::*;

    fn subject() -> CacheSubject {
        CacheSubject {
            tenant_id: "ten".into(),
            guard_policy_id: Some("strict".into()),
            semantic_cache_enabled: false,
        }
    }

    fn req(task: Task, protocol: Protocol, stream: bool) -> CanonicalRequest {
        CanonicalRequest {
            request_id: "r".into(),
            protocol,
            task,
            model: "exaone".into(),
            stream,
            body: Value::Null,
            input_modalities: BTreeSet::new(),
            audio_bytes: None,
            tenant_id: "ten".into(),
            route_hint: None,
            vault_roundtrip: true,
        }
    }

    fn chat_body() -> Value {
        json!({"model":"exaone","temperature":0.0,"messages":[
            {"role":"system","content":"sys"},{"role":"user","content":"hi"}]})
    }

    struct T {
        settings: CacheSettings,
        subject: CacheSubject,
        headers: HeaderMap,
        req: CanonicalRequest,
        body: Value,
        guardrail: GuardrailAction,
        hops: u32,
    }

    impl T {
        fn chat() -> Self {
            Self {
                settings: CacheSettings::default(),
                subject: subject(),
                headers: HeaderMap::new(),
                req: req(Task::Chat, Protocol::OpenAiChat, false),
                body: chat_body(),
                guardrail: GuardrailAction::Allow,
                hops: 0,
            }
        }
        fn embed(input: Value) -> Self {
            let mut t = Self::chat();
            t.req = req(Task::Embedding, Protocol::OpenAiEmbeddings, false);
            t.body = json!({"model":"bge-m3","input":input});
            t
        }
        fn decide(&self) -> Decision {
            decide(&Ctx {
                settings: &self.settings,
                subject: &self.subject,
                headers: &self.headers,
                req: &self.req,
                body: &self.body,
                guardrail: self.guardrail,
                fallback_hops: self.hops,
            })
        }
        fn key(&self) -> String {
            match self.decide() {
                Decision::Eligible(p) => p.key,
                Decision::Bypass(r) => panic!("bypass: {r}"),
            }
        }
    }

    #[test]
    fn deterministic_chat_is_eligible_with_versioned_key() {
        let k = T::chat().key();
        assert!(k.starts_with("nopsy:cache:v1:"), "{k}");
        assert_eq!(k, T::chat().key(), "같은 입력은 같은 키");
    }

    #[test]
    fn bypass_conditions() {
        let mut t = T::chat();
        t.guardrail = GuardrailAction::Redacted;
        assert_eq!(t.decide(), Decision::Bypass("guardrail"));

        let mut t = T::chat();
        t.headers.insert("cache-control", HeaderValue::from_static("no-cache"));
        assert_eq!(t.decide(), Decision::Bypass("cache_control"));
        t.headers
            .insert("cache-control", HeaderValue::from_static("max-age=0, no-store"));
        assert_eq!(t.decide(), Decision::Bypass("cache_control"));

        let mut t = T::chat();
        t.body["temperature"] = json!(0.7);
        assert_eq!(t.decide(), Decision::Bypass("temperature"));
        t.settings.cache_max_temperature = 0.7;
        assert!(matches!(t.decide(), Decision::Eligible(_)));

        let mut t = T::chat();
        t.body.as_object_mut().unwrap().remove("temperature");
        assert_eq!(t.decide(), Decision::Bypass("temperature"), "미지정은 비결정으로 간주");

        let mut t = T::chat();
        t.hops = 1;
        assert_eq!(t.decide(), Decision::Bypass("fallback"));

        let mut t = T::chat();
        t.req.protocol = Protocol::OllamaChat;
        assert_eq!(t.decide(), Decision::Bypass("protocol"));

        let mut t = T::chat();
        t.req.input_modalities = BTreeSet::from([Modality::Image]);
        assert_eq!(t.decide(), Decision::Bypass("modality"));
        t.req.input_modalities = BTreeSet::from([Modality::Audio]);
        assert_eq!(t.decide(), Decision::Bypass("modality"));

        let mut t = T::chat();
        t.req.task = Task::Rerank;
        assert_eq!(t.decide(), Decision::Bypass("task"));
        t.req.task = Task::AudioTranscription;
        assert_eq!(t.decide(), Decision::Bypass("task"));
    }

    #[test]
    fn chat_key_ignores_cosmetic_differences_but_not_semantic_ones() {
        let base = T::chat().key();
        let mut t = T::chat();
        t.body["messages"][1]["content"] = json!("  hi \r\n");
        // 앞뒤 공백·CRLF만 다르면 같은 키.
        assert_eq!(t.key(), base);
        t.body["messages"][1]["content"] = json!([{"type":"text","text":"hi"}]);
        assert_eq!(t.key(), base, "텍스트 파트 배열은 문자열과 동치");

        let mut t = T::chat();
        t.body["stream_options"] = json!({"include_usage": true});
        t.body["user"] = json!("u1");
        t.body["model"] = json!("exaone-resolved");
        assert_eq!(t.key(), base, "model·stream_options·user는 키에 영향 없음");

        for (field, v) in [
            ("n", json!(2)),
            ("top_p", json!(0.5)),
            ("max_tokens", json!(5)),
            ("seed", json!(1)),
            ("logprobs", json!(true)),
        ] {
            let mut t = T::chat();
            t.body[field] = v;
            assert_ne!(t.key(), base, "{field}는 키에 반영");
        }
        let mut t = T::chat();
        t.body["messages"][1]["content"] = json!("hello");
        assert_ne!(t.key(), base);
        let mut t = T::chat();
        t.req.stream = true;
        assert_ne!(t.key(), base, "stream 플래그 분리");
    }

    #[test]
    fn namespace_isolates_tenant_model_system_tools_and_policy() {
        let base = T::chat().key();
        let ns = |k: &str| k.rsplit_once(':').unwrap().0.to_string();
        let mut t = T::chat();
        t.subject.tenant_id = "other".into();
        t.req.tenant_id = "other".into();
        assert_ne!(ns(&t.key()), ns(&base));
        let mut t = T::chat();
        t.req.model = "other-alias".into();
        assert_ne!(ns(&t.key()), ns(&base));
        let mut t = T::chat();
        t.body["messages"][0]["content"] = json!("different system");
        assert_ne!(ns(&t.key()), ns(&base));
        let mut t = T::chat();
        t.body["tools"] = json!([{"type":"function","function":{"name":"f"}}]);
        assert_ne!(ns(&t.key()), ns(&base));
        let mut t = T::chat();
        t.subject.guard_policy_id = Some("lenient".into());
        assert_ne!(ns(&t.key()), ns(&base));
        let mut t = T::chat();
        t.settings.guard_policy_version = "v2".into();
        assert_ne!(ns(&t.key()), ns(&base));
        // 태스크 격리: chat 네임스페이스와 embedding 네임스페이스는 다르다.
        assert_ne!(ns(&T::embed(json!("hi")).key()), ns(&base));
    }

    fn semantic(t: &T) -> Option<SemanticQuery> {
        match t.decide() {
            Decision::Eligible(p) => p.semantic,
            Decision::Bypass(r) => panic!("bypass: {r}"),
        }
    }

    #[test]
    fn semantic_query_only_for_enabled_text_singleton_chat() {
        let mut t = T::chat();
        assert_eq!(semantic(&t), None, "키에서 비활성");
        t.subject.semantic_cache_enabled = true;
        let q = semantic(&t).expect("싱글턴 + 활성");
        assert_eq!(q.text, "hi");

        // 질의 텍스트가 달라도 네임스페이스(ns)는 같고, 샘플링·stream·system이 다르면 달라진다.
        let mut t2 = T::chat();
        t2.subject.semantic_cache_enabled = true;
        t2.body["messages"][1]["content"] = json!("hello there");
        assert_eq!(semantic(&t2).unwrap().ns, q.ns);
        for f in [
            |t: &mut T| t.body["max_tokens"] = json!(5),
            |t: &mut T| t.req.stream = true,
            |t: &mut T| t.body["messages"][0]["content"] = json!("other"),
            |t: &mut T| t.req.model = "alias2".into(),
            |t: &mut T| t.subject.tenant_id = "other".into(),
        ] {
            let mut t3 = T::chat();
            t3.subject.semantic_cache_enabled = true;
            f(&mut t3);
            assert_ne!(semantic(&t3).unwrap().ns, q.ns);
        }

        let off = |mut t: T, f: fn(&mut T)| {
            t.subject.semantic_cache_enabled = true;
            f(&mut t);
            semantic(&t)
        };
        assert_eq!(
            off(T::chat(), |t| t.body["messages"] = json!([
            {"role":"user","content":"a"},{"role":"assistant","content":"b"},{"role":"user","content":"c"}])),
            None
        );
        assert_eq!(
            off(T::chat(), |t| t.body["messages"]
                .as_array_mut()
                .unwrap()
                .push(json!({"role":"tool","content":"x"}))),
            None
        );
        assert_eq!(off(T::chat(), |t| t.body["tool_choice"] = json!("auto")), None);
        assert!(off(T::chat(), |t| t.body["tool_choice"] = json!("none")).is_some());
        assert_eq!(
            off(T::chat(), |t| t.body["messages"][1]["content"] = json!([
            {"type":"text","text":"a"},{"type":"text","text":"b"}])),
            None,
            "멀티 파트는 보수적으로 제외"
        );
        assert!(
            off(T::chat(), |t| t.body["messages"][1]["content"] =
                json!([{"type":"text","text":"a"}]))
            .is_some()
        );
        let mut e = T::embed(json!("x"));
        e.subject.semantic_cache_enabled = true;
        assert_eq!(semantic(&e), None, "embedding은 L3 대상 아님");
    }

    #[test]
    fn embedding_keys_normalize_inputs() {
        let base = T::embed(json!("hello")).key();
        assert_eq!(T::embed(json!(["hello"])).key(), base);
        assert_eq!(T::embed(json!(" hello\n")).key(), base);
        let mut t = T::embed(json!("hello"));
        t.body["encoding_format"] = json!("float");
        assert_eq!(t.key(), base, "기본 encoding_format = float");
        t.body["encoding_format"] = json!("base64");
        assert_ne!(t.key(), base);
        let mut t = T::embed(json!("hello"));
        t.body["dimensions"] = json!(256);
        assert_ne!(t.key(), base);
        assert_ne!(T::embed(json!(["hello", "x"])).key(), base);
        // 토큰 ID 배열 입력은 텍스트 전용이 아니므로 우회.
        assert_eq!(T::embed(json!([1, 2, 3])).decide(), Decision::Bypass("non_text_input"));
        // embedding은 temperature 규칙의 대상이 아니다.
        assert!(matches!(T::embed(json!("x")).decide(), Decision::Eligible(_)));
    }

    #[test]
    fn aura_profile_caches_omitted_temperature_and_fallback() {
        let mut t = T::chat();
        t.settings.profile = CacheProfile::Aura;
        t.body.as_object_mut().unwrap().remove("temperature");
        t.hops = 1;
        t.req.stream = true;
        assert!(matches!(t.decide(), Decision::Eligible(_)));
        let stream_key = t.key();
        t.req.stream = false;
        assert_eq!(t.key(), stream_key, "stream은 키에 넣지 않음");
        t.body["tools"] = json!([{"type":"function","function":{"name":"x"}}]);
        assert_ne!(t.key(), stream_key);
    }

    #[test]
    fn aura_profile_keeps_multimodal_and_embeddings_out_of_nopsy_bypass() {
        let mut t = T::chat();
        t.settings.profile = CacheProfile::Aura;
        t.req.input_modalities = BTreeSet::from([Modality::Image]);
        assert!(
            matches!(t.decide(), Decision::Eligible(_)),
            "현행 Aura는 이미지 요청도 exact-match"
        );
        t.req.task = Task::Embedding;
        t.req.protocol = Protocol::OpenAiEmbeddings;
        assert_eq!(t.decide(), Decision::Bypass("task"));
    }
}

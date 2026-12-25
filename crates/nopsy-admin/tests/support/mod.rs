#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode},
};
use http::Response;
use http_body_util::BodyExt;
use kube::client::Body as KubeBody;
use nopsy_admin::{
    audit::MemoryAudit,
    auth::{TokenVerifier, hash_secret},
    build_router,
    kube_store::KubeStore,
    monitoring::{FakeScraper, MonitoringHub},
    state::{AdminState, Clock},
    valkey::FakeValkey,
};
use serde_json::{Value, json};
use tower::ServiceExt;

pub const NS: &str = "nopsy-serving";
pub const ADMIN_TOKEN: &str = "adm_super_secret_token_2026";

#[derive(Default)]
struct KubeState {
    objects: BTreeMap<String, Value>,
    next_rv: u64,
    pub calls: Vec<(String, String)>,
}

#[derive(Clone, Default)]
pub struct FakeKube(Arc<Mutex<KubeState>>);

fn status_json(code: u16, reason: &str, msg: &str) -> Value {
    json!({
        "kind": "Status",
        "apiVersion": "v1",
        "metadata": {},
        "status": if code < 300 { "Success" } else { "Failure" },
        "message": msg,
        "reason": reason,
        "code": code
    })
}

fn matches_selector(obj: &Value, sel: &str) -> bool {
    sel.split(',').filter(|s| !s.is_empty()).all(|kv| {
        let decoded = kv.replace("%3D", "=").replace("%2F", "/");
        let Some((k, v)) = decoded.split_once('=') else {
            return true;
        };
        obj["metadata"]["labels"][k].as_str() == Some(v)
    })
}

fn merge_patch(target: &mut Value, patch: &Value) {
    match (target, patch) {
        (Value::Object(t), Value::Object(p)) => {
            for (k, v) in p {
                if v.is_null() {
                    t.remove(k);
                } else if t.contains_key(k) && t[k].is_object() && v.is_object() {
                    merge_patch(t.get_mut(k).unwrap(), v);
                } else {
                    t.insert(k.clone(), v.clone());
                }
            }
        }
        (t, p) => *t = p.clone(),
    }
}

impl FakeKube {
    pub fn seed(&self, path: &str, mut obj: Value) -> String {
        let mut st = self.0.lock().unwrap();
        st.next_rv += 1;
        let rv = st.next_rv.to_string();
        if obj.get("metadata").is_none() {
            obj["metadata"] = json!({});
        }
        obj["metadata"]["resourceVersion"] = json!(rv);
        st.objects.insert(path.to_string(), obj);
        rv
    }

    pub fn get_raw(&self, path: &str) -> Option<Value> {
        self.0.lock().unwrap().objects.get(path).cloned()
    }

    pub fn calls(&self) -> Vec<(String, String)> {
        self.0.lock().unwrap().calls.clone()
    }

    pub fn clear_calls(&self) {
        self.0.lock().unwrap().calls.clear();
    }

    pub fn client(&self) -> kube::Client {
        let (svc, mut handle) = tower_test::mock::pair::<Request<KubeBody>, Response<KubeBody>>();
        let me = self.clone();
        tokio::spawn(async move {
            while let Some((req, send)) = handle.next_request().await {
                let (code, body) = me.handle(req).await;
                send.send_response(
                    Response::builder()
                        .status(code)
                        .header("content-type", "application/json")
                        .body(KubeBody::from(serde_json::to_vec(&body).unwrap()))
                        .unwrap(),
                );
            }
        });
        kube::Client::new(svc, NS)
    }

    async fn handle(&self, req: Request<KubeBody>) -> (u16, Value) {
        let method = req.method().to_string();
        let path = req.uri().path().to_string();
        let query = req.uri().query().unwrap_or("").to_string();
        let content_type = req
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = req.into_body().collect_bytes().await.unwrap();
        let mut st = self.0.lock().unwrap();
        st.calls.push((method.clone(), path.clone()));

        match method.as_str() {
            "GET" => {
                if let Some(o) = st.objects.get(&path) {
                    return (200, o.clone());
                }
                let prefix = format!("{path}/");
                let sel = query
                    .split('&')
                    .find_map(|q| q.strip_prefix("labelSelector="))
                    .unwrap_or("");
                let items: Vec<Value> = st
                    .objects
                    .iter()
                    .filter(|(k, _)| k.starts_with(&prefix) && !k[prefix.len()..].contains('/'))
                    .map(|(_, v)| v.clone())
                    .filter(|v| matches_selector(v, sel))
                    .collect();
                // 단건 조회 경로면(복수형 컬렉션이 아니면) 404 반환.
                let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
                let is_collection = match segs.first().copied() {
                    Some("api") => segs.len() == 3 || segs.len() == 5,
                    Some("apis") => segs.len() == 4 || segs.len() == 6,
                    _ => false,
                };
                if is_collection {
                    return (
                        200,
                        json!({
                            "apiVersion": "v1",
                            "kind": "List",
                            "metadata": {"resourceVersion": st.next_rv.to_string()},
                            "items": items
                        }),
                    );
                }
                (404, status_json(404, "NotFound", &format!("{path} not found")))
            }
            "POST" => {
                let mut obj: Value = serde_json::from_slice(&bytes).unwrap();
                let name = obj["metadata"]["name"].as_str().unwrap_or("").to_string();
                let item_path = format!("{path}/{name}");
                if st.objects.contains_key(&item_path) {
                    return (
                        409,
                        status_json(409, "AlreadyExists", &format!("{name} already exists")),
                    );
                }
                st.next_rv += 1;
                let rv = st.next_rv.to_string();
                obj["metadata"]["resourceVersion"] = json!(rv);
                if obj["metadata"]["namespace"].is_null() {
                    obj["metadata"]["namespace"] = json!(NS);
                }
                st.objects.insert(item_path, obj.clone());
                (201, obj)
            }
            "PUT" => {
                let Some(existing) = st.objects.get(&path).cloned() else {
                    return (404, status_json(404, "NotFound", &format!("{path} not found")));
                };
                let mut incoming: Value = serde_json::from_slice(&bytes).unwrap();
                let cur_rv = existing["metadata"]["resourceVersion"].as_str().unwrap_or("");
                let in_rv = incoming["metadata"]["resourceVersion"].as_str().unwrap_or("");
                if !in_rv.is_empty() && in_rv != cur_rv {
                    return (409, status_json(409, "Conflict", "resourceVersion conflict"));
                }
                st.next_rv += 1;
                let rv = st.next_rv.to_string();
                incoming["metadata"]["resourceVersion"] = json!(rv);
                st.objects.insert(path, incoming.clone());
                (200, incoming)
            }
            "PATCH" => {
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                if let Some(base) = path.strip_suffix("/status") {
                    let Some(mut existing) = st.objects.get(base).cloned() else {
                        return (404, status_json(404, "NotFound", &format!("{base} not found")));
                    };
                    existing["status"] = body["status"].clone();
                    st.next_rv += 1;
                    existing["metadata"]["resourceVersion"] = json!(st.next_rv.to_string());
                    st.objects.insert(base.to_string(), existing.clone());
                    return (200, existing);
                }
                if content_type.contains("merge-patch") {
                    let Some(mut existing) = st.objects.get(&path).cloned() else {
                        return (404, status_json(404, "NotFound", &format!("{path} not found")));
                    };
                    merge_patch(&mut existing, &body);
                    st.next_rv += 1;
                    existing["metadata"]["resourceVersion"] = json!(st.next_rv.to_string());
                    st.objects.insert(path, existing.clone());
                    return (200, existing);
                }
                // Server-Side Apply
                let mut obj = body;
                if let Some(old) = st.objects.get(&path)
                    && !old["status"].is_null()
                {
                    obj["status"] = old["status"].clone();
                }
                st.next_rv += 1;
                obj["metadata"]["resourceVersion"] = json!(st.next_rv.to_string());
                st.objects.insert(path, obj.clone());
                (200, obj)
            }
            "DELETE" => {
                let Some(existing) = st.objects.get(&path).cloned() else {
                    return (404, status_json(404, "NotFound", &format!("{path} not found")));
                };
                if !bytes.is_empty()
                    && let Ok(opts) = serde_json::from_slice::<Value>(&bytes)
                    && let Some(req_rv) = opts["preconditions"]["resourceVersion"].as_str()
                {
                    let cur_rv = existing["metadata"]["resourceVersion"].as_str().unwrap_or("");
                    if req_rv != cur_rv {
                        return (409, status_json(409, "Conflict", "delete resourceVersion conflict"));
                    }
                }
                let removed = st.objects.remove(&path).unwrap();
                (200, removed)
            }
            _ => (405, status_json(405, "MethodNotAllowed", &method)),
        }
    }
}

pub struct TestEnv {
    pub kube: FakeKube,
    pub valkey: Arc<FakeValkey>,
    pub scraper: FakeScraper,
    pub monitoring: Arc<MonitoringHub>,
    pub audit: Arc<MemoryAudit>,
    pub state: AdminState,
    pub app: Router,
}

impl TestEnv {
    pub fn new(now_ms: u64) -> Self {
        Self::with_static(now_ms, None)
    }

    pub fn with_static(now_ms: u64, static_dir: Option<PathBuf>) -> Self {
        Self::with_options(now_ms, static_dir, None, 5, 1800, 500)
    }

    pub fn with_options(
        now_ms: u64,
        static_dir: Option<PathBuf>,
        gateway_config_file: Option<PathBuf>,
        scrape_interval_secs: u64,
        retention_secs: u64,
        max_circuit_events: usize,
    ) -> Self {
        let kube = FakeKube::default();
        let valkey = Arc::new(FakeValkey::default());
        let scraper = FakeScraper::default();
        let monitoring = MonitoringHub::new(
            Arc::new(scraper.clone()),
            scrape_interval_secs,
            retention_secs,
            max_circuit_events,
        );
        let audit = Arc::new(MemoryAudit::default());
        let auth = Arc::new(TokenVerifier::from_digest(&hash_secret(ADMIN_TOKEN)).unwrap());
        let clock: Clock = Arc::new(move || now_ms);
        let state = AdminState {
            auth,
            valkey: valkey.clone(),
            kube: KubeStore::new(
                kube.client(),
                NS,
                "nopsy-gateway-keys",
                "nopsy-routing",
                "nopsy-model-catalog",
                "nopsy-placement-specs",
            ),
            monitoring: monitoring.clone(),
            audit: audit.clone(),
            clock,
            static_dir,
            gateway_config_file,
        };
        let app = build_router(state.clone());
        Self {
            kube,
            valkey,
            scraper,
            monitoring,
            audit,
            state,
            app,
        }
    }

    pub async fn request(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value, String) {
        let mut b = Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        if let Some(rv) = if_match {
            b = b.header("if-match", rv);
        }
        let req_body = match body {
            Some(v) => {
                b = b.header("content-type", "application/json");
                Body::from(serde_json::to_vec(&v).unwrap())
            }
            None => Body::empty(),
        };
        let resp = self.app.clone().oneshot(b.body(req_body).unwrap()).await.unwrap();
        let status = resp.status();
        let raw_bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let raw_text = String::from_utf8_lossy(&raw_bytes).into_owned();
        let val = serde_json::from_slice(&raw_bytes).unwrap_or(Value::Null);
        (status, val, raw_text)
    }

    pub async fn get(&self, uri: &str) -> (StatusCode, Value, String) {
        self.request(Method::GET, uri, Some(ADMIN_TOKEN), None, None).await
    }
}

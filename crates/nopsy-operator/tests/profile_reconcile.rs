//! 프로파일 세션 조정: drain → Pod 생성 → 삭제 후 replica 복구·PVC 보존.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use http::{Request, Response};
use kube::client::Body;
use nopsy_operator::crd::{NopsyModel, Phase};
use nopsy_operator::profile::{NopsyProfile, NopsyProfileSpec};
use nopsy_operator::profile_controller::{cleanup, reconcile_once};
use serde_json::{Value, json};

const NS: &str = "nopsy-serving";
const MODEL: &str = "exaone-3-5-32b";
const MODEL_PATH: &str = "/apis/nopsy.ai/v1alpha1/namespaces/nopsy-serving/nopsymodels/exaone-3-5-32b";
const PROFILE_PATH: &str = "/apis/nopsy.ai/v1alpha1/namespaces/nopsy-serving/nopsyprofiles/session";
const DEPLOY: &str = "/apis/apps/v1/namespaces/nopsy-serving/deployments/exaone-3-5-32b";
const POD: &str = "/api/v1/namespaces/nopsy-serving/pods/session-pod";
const CLAIM: &str = "/apis/resource.k8s.io/v1/namespaces/nopsy-serving/resourceclaimtemplates/session-npu";
const PVC: &str = "/api/v1/namespaces/nopsy-serving/persistentvolumeclaims/exaone-3-5-32b-compile-cache";

#[derive(Default)]
struct State {
    objects: BTreeMap<String, Value>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);

fn status_json(code: u16, reason: &str) -> Value {
    json!({"kind":"Status","apiVersion":"v1","metadata":{},"status": if code < 300 {"Success"} else {"Failure"},
           "message": reason, "reason": reason, "code": code})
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

impl Fake {
    fn client(&self) -> kube::Client {
        let (svc, mut handle) = tower_test::mock::pair::<Request<Body>, Response<Body>>();
        let me = self.clone();
        tokio::spawn(async move {
            while let Some((req, send)) = handle.next_request().await {
                let (code, body) = me.handle(req).await;
                send.send_response(
                    Response::builder()
                        .status(code)
                        .header("content-type", "application/json")
                        .body(Body::from(serde_json::to_vec(&body).unwrap()))
                        .unwrap(),
                );
            }
        });
        kube::Client::new(svc, NS)
    }

    async fn handle(&self, req: Request<Body>) -> (u16, Value) {
        let method = req.method().to_string();
        let path = req.uri().path().to_string();
        let content_type = req
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = req.into_body().collect_bytes().await.unwrap();
        let mut st = self.0.lock().unwrap();
        match method.as_str() {
            "GET" => {
                if let Some(o) = st.objects.get(&path) {
                    return (200, o.clone());
                }
                let prefix = format!("{path}/");
                let items: Vec<Value> = st
                    .objects
                    .iter()
                    .filter(|(k, _)| k.starts_with(&prefix) && !k[prefix.len()..].contains('/'))
                    .map(|(_, v)| v.clone())
                    .collect();
                if path.ends_with("nopsyprofiles")
                    || path.ends_with("resourceslices")
                    || path.ends_with("resourceclaims")
                    || path.ends_with("nopsymodels")
                {
                    return (
                        200,
                        json!({"apiVersion":"v1","kind":"List","metadata":{},"items": items}),
                    );
                }
                (404, status_json(404, "NotFound"))
            }
            "POST" => {
                let obj: Value = serde_json::from_slice(&bytes).unwrap();
                let name = obj["metadata"]["name"].as_str().unwrap_or("").to_string();
                st.objects.insert(format!("{path}/{name}"), obj.clone());
                (201, obj)
            }
            "PATCH" => {
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                if let Some(base) = path.strip_suffix("/status") {
                    let Some(existing) = st.objects.get_mut(base) else {
                        return (404, status_json(404, "NotFound"));
                    };
                    existing["status"] = body["status"].clone();
                    return (200, existing.clone());
                }
                if content_type.contains("merge-patch") {
                    let Some(existing) = st.objects.get_mut(&path) else {
                        return (404, status_json(404, "NotFound"));
                    };
                    merge_patch(existing, &body);
                    return (200, existing.clone());
                }
                (415, status_json(415, "Unsupported"))
            }
            "DELETE" => {
                st.objects.remove(&path);
                (200, status_json(200, "Deleted"))
            }
            m => panic!("unexpected {m} {path}"),
        }
    }

    fn put(&self, path: &str, v: Value) {
        self.0.lock().unwrap().objects.insert(path.into(), v);
    }

    fn get(&self, path: &str) -> Option<Value> {
        self.0.lock().unwrap().objects.get(path).cloned()
    }
}

fn ready_model() -> Value {
    let mut nm: Value = serde_yaml::from_str(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/k8s/base/samples/exaone-3-5-32b.yaml"),
        )
        .unwrap(),
    )
    .unwrap();
    nm["metadata"]["namespace"] = json!(NS);
    nm["metadata"]["uid"] = json!("uid-model");
    nm["status"] = json!({"phase": "Ready", "readyReplicas": 2});
    nm
}

fn session() -> NopsyProfile {
    let mut p = NopsyProfile::new(
        "session",
        NopsyProfileSpec {
            model: MODEL.into(),
            role: "agg".into(),
            ttl_seconds: 1800,
        },
    );
    p.metadata.namespace = Some(NS.into());
    p.metadata.uid = Some("uid-profile".into());
    p
}

#[tokio::test]
async fn drain_creates_pod_and_cleanup_restores_serving_without_dropping_pvc() {
    let fake = Fake::default();
    fake.put(MODEL_PATH, ready_model());
    fake.put(PROFILE_PATH, serde_json::to_value(session()).unwrap());
    fake.put(
        DEPLOY,
        json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {"name": MODEL, "namespace": NS},
            "spec": {"replicas": 2},
            "status": {"readyReplicas": 2}
        }),
    );
    fake.put(
        PVC,
        json!({
            "apiVersion": "v1",
            "kind": "PersistentVolumeClaim",
            "metadata": {"name": "exaone-3-5-32b-compile-cache", "namespace": NS}
        }),
    );

    let client = fake.client();
    let profile = session();
    reconcile_once(&profile, &client).await.unwrap();
    let model = fake.get(MODEL_PATH).unwrap();
    assert_eq!(model["metadata"]["annotations"]["nopsy.ai/profile-drain"], "agg");
    assert_eq!(fake.get(PROFILE_PATH).unwrap()["status"]["phase"], "Preparing");
    assert!(fake.get(POD).is_none());

    fake.put(
        DEPLOY,
        json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {"name": MODEL, "namespace": NS},
            "spec": {"replicas": 1},
            "status": {"readyReplicas": 1}
        }),
    );
    reconcile_once(&profile, &client).await.unwrap();
    assert!(fake.get(CLAIM).is_some());
    let pod = fake.get(POD).expect("profile pod");
    let labels = &pod["metadata"]["labels"];
    assert!(labels.get("nopsy.ai/model").is_none());
    assert_eq!(labels["nopsy.ai/role"], "profile");

    let mut ready_pod = pod;
    ready_pod["status"] = json!({"conditions": [{"type": "Ready", "status": "True"}]});
    fake.put(POD, ready_pod);
    let mut current = session();
    current.status = Some(nopsy_operator::profile::NopsyProfileStatus {
        phase: nopsy_operator::profile::ProfilePhase::Preparing,
        mode: Some(nopsy_operator::profile::ProfileMode::Drain),
        ..Default::default()
    });
    reconcile_once(&current, &client).await.unwrap();
    assert_eq!(fake.get(PROFILE_PATH).unwrap()["status"]["phase"], "Ready");

    cleanup(&current, &client).await.unwrap();
    assert!(fake.get(POD).is_none());
    assert!(fake.get(CLAIM).is_none());
    assert!(fake.get(PVC).is_some());
    let model = fake.get(MODEL_PATH).unwrap();
    assert!(model["metadata"]["annotations"]["nopsy.ai/profile-drain"].is_null());

    let rendered_replicas = {
        let mut nm: NopsyModel = serde_json::from_value(fake.get(MODEL_PATH).unwrap()).unwrap();
        nm.status.as_mut().unwrap().phase = Phase::Ready;
        nopsy_operator::render::render(&nm).unwrap().units[0].replicas
    };
    assert_eq!(rendered_replicas, 2);
}

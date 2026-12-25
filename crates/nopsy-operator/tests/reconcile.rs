//! 조정 루프 테스트: 인메모리 가짜 API 서버(`tower-test` mock)로 실제 `kube::Client` 경로를 검증한다.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use http::{Request, Response};
use kube::client::Body;
use nopsy_operator::controller::{cleanup, reconcile_once, reconcile_once_with};
use nopsy_operator::crd::{NopsyModel, Phase};
use serde_json::{Value, json};

const NS: &str = "nopsy-serving";
const CR: &str = "exaone";
const CR_PATH: &str = "/apis/nopsy.ai/v1alpha1/namespaces/nopsy-serving/nopsymodels/exaone";
const DEPLOY: &str = "/apis/apps/v1/namespaces/nopsy-serving/deployments/exaone";
const PVC: &str = "/api/v1/namespaces/nopsy-serving/persistentvolumeclaims/exaone-compile-cache";
const CM: &str = "/api/v1/namespaces/nopsy-serving/configmaps/nopsy-model-catalog";

#[derive(Default)]
struct State {
    objects: BTreeMap<String, Value>,
    log: Vec<(String, String)>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);

fn status_json(code: u16, reason: &str) -> Value {
    json!({"kind":"Status","apiVersion":"v1","metadata":{},"status":if code<300 {"Success"} else {"Failure"},
           "message":reason,"reason":reason,"code":code})
}

fn matches_selector(obj: &Value, sel: &str) -> bool {
    sel.split(',').filter(|s| !s.is_empty()).all(|kv| {
        let (k, v) = kv.split_once('=').unwrap();
        obj["metadata"]["labels"][k] == v
    })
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
        let query = req.uri().query().unwrap_or("").to_string();
        let content_type = req
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = req.into_body().collect_bytes().await.unwrap();
        let mut st = self.0.lock().unwrap();
        st.log.push((method.clone(), path.clone()));
        match method.as_str() {
            "GET" => {
                if let Some(o) = st.objects.get(&path) {
                    return (200, o.clone());
                }
                let prefix = format!("{path}/");
                let sel = query
                    .split('&')
                    .find_map(|q| q.strip_prefix("labelSelector="))
                    .map(|s| s.replace("%3D", "=").replace("%2C", ",").replace("%2F", "/"))
                    .unwrap_or_default();
                let items: Vec<Value> = st
                    .objects
                    .iter()
                    .filter(|(k, o)| {
                        k.strip_prefix(&prefix).is_some_and(|r| !r.contains('/')) && matches_selector(o, &sel)
                    })
                    .map(|(_, o)| o.clone())
                    .collect();
                if !items.is_empty() || is_collection(&path) {
                    return (
                        200,
                        json!({"apiVersion":"v1","kind":"List","metadata":{},"items":items}),
                    );
                }
                (404, status_json(404, "NotFound"))
            }
            "PATCH" => {
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                if let Some(base) = path.strip_suffix("/status") {
                    let Some(o) = st.objects.get_mut(base) else {
                        return (404, status_json(404, "NotFound"));
                    };
                    o["status"] = body["status"].clone();
                    return (200, o.clone());
                }
                if content_type.contains("merge-patch") {
                    let Some(o) = st.objects.get_mut(&path) else {
                        return (404, status_json(404, "NotFound"));
                    };
                    json_merge(o, &body);
                    return (200, o.clone());
                }
                let mut obj = body;
                if let Some(old) = st.objects.get(&path)
                    && !old["status"].is_null()
                {
                    obj["status"] = old["status"].clone();
                }
                st.objects.insert(path, obj.clone());
                (200, obj)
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
    fn mark(&self) -> usize {
        self.0.lock().unwrap().log.len()
    }
    fn writes_since(&self, mark: usize) -> Vec<String> {
        self.0.lock().unwrap().log[mark..]
            .iter()
            .filter(|(m, _)| m != "GET")
            .map(|(m, p)| {
                format!(
                    "{m} {}",
                    p.rsplit('/')
                        .take(2)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect::<Vec<_>>()
                        .join("/")
                )
            })
            .collect()
    }
}

fn is_collection(path: &str) -> bool {
    [
        "/nopsymodels",
        "/jobs",
        "/resourceslices",
        "/resourceclaims",
        "/resourceclaimtemplates",
        "/pods",
    ]
    .iter()
    .any(|s| path.ends_with(s))
}

/// JSON merge patch(RFC 7386).
fn json_merge(target: &mut Value, patch: &Value) {
    if let Value::Object(p) = patch {
        if !target.is_object() {
            *target = json!({});
        }
        for (k, v) in p {
            if v.is_null() {
                target.as_object_mut().unwrap().remove(k);
            } else {
                json_merge(
                    target.as_object_mut().unwrap().entry(k.clone()).or_insert(Value::Null),
                    v,
                );
            }
        }
    } else {
        *target = patch.clone();
    }
}

fn cr_json(extra_spec: Value) -> Value {
    let mut spec: Value = serde_yaml::from_str(
        r#"
servedModelName: exaone-3.5-32b
source: { hfId: LGAI/EXAONE-3.5-32B-Instruct, revision: 0123456789abcdef0123456789abcdef01234567 }
task: chat
image: repo.rebellions.ai/rebellions/rbln-serve:0.12.1
npu: { product: RBLN-CA25, devicesPerReplica: 4 }
replicas: 1
engine: { modelImpl: transformers, maxModelLen: 8192, blockSize: 4096, maxNumBatchedTokens: 128, maxNumSeqs: 4 }
compileCache: { storageClassName: rwx, size: 100Gi }
"#,
    )
    .unwrap();
    for (k, v) in extra_spec.as_object().into_iter().flatten() {
        spec[k] = v.clone();
    }
    json!({"apiVersion":"nopsy.ai/v1alpha1","kind":"NopsyModel",
           "metadata":{"name":CR,"namespace":NS,"uid":"uid-1"},"spec":spec})
}

async fn current(fake: &Fake) -> NopsyModel {
    serde_json::from_value(fake.get(CR_PATH).unwrap()).unwrap()
}

fn phase(fake: &Fake) -> String {
    fake.get(CR_PATH).unwrap()["status"]["phase"]
        .as_str()
        .unwrap()
        .to_string()
}

fn warmup_path(fake: &Fake) -> String {
    fake.0
        .lock()
        .unwrap()
        .objects
        .keys()
        .find(|k| k.contains("/jobs/exaone-warmup-"))
        .cloned()
        .expect("warmup job")
}

fn deploy_ready(fake: &Fake, hash_of: &Value, ready: i64) {
    let mut d = hash_of.clone();
    d["status"] = json!({"readyReplicas": ready, "updatedReplicas": ready, "replicas": ready});
    fake.put(DEPLOY, d);
}

#[tokio::test]
async fn first_deploy_orders_pvc_before_warmup_and_creates_no_deployment() {
    let fake = Fake::default();
    fake.put(CR_PATH, cr_json(json!({})));
    let client = fake.client();
    let m = fake.mark();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let w = fake.writes_since(m);
    let pos = |needle: &str| {
        w.iter()
            .position(|x| x.contains(needle))
            .unwrap_or_else(|| panic!("{needle} in {w:?}"))
    };
    assert!(pos("persistentvolumeclaims") < pos("jobs"), "PVC → Warm-up: {w:?}");
    assert!(
        !w.iter().any(|x| x.contains("deployments")),
        "Warm-up 전에는 Deployment 없음: {w:?}"
    );
    assert_eq!(phase(&fake), "WarmingUp");
    // 카탈로그 ConfigMap은 존재하되 비어 있다(게이트웨이 마운트용).
    assert!(fake.get(CM).unwrap()["data"]["models.yaml"].as_str().unwrap().trim() == "[]");
}

#[tokio::test]
async fn full_lifecycle_warmup_rollout_ready_and_catalog() {
    let fake = Fake::default();
    fake.put(CR_PATH, cr_json(json!({})));
    let client = fake.client();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    // Warm-up 진행 중 → Deployment 없음.
    let wp = warmup_path(&fake);
    fake.0.lock().unwrap().objects.get_mut(&wp).unwrap()["status"] = json!({"active": 1});
    let m = fake.mark();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    assert!(!fake.writes_since(m).iter().any(|x| x.contains("deployments")));
    // Warm-up 성공 → Deployment 롤아웃.
    let wp = warmup_path(&fake);
    fake.0.lock().unwrap().objects.get_mut(&wp).unwrap()["status"] = json!({"succeeded": 1});
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let d = fake.get(DEPLOY).expect("deployment applied");
    assert_eq!(d["spec"]["replicas"], 1);
    assert_eq!(phase(&fake), "WarmingUp");
    // 아직 Ready 아님 → 카탈로그 비어 있음. Pod Ready 후 → Ready + 카탈로그 반영.
    assert_eq!(
        fake.get(CM).unwrap()["data"]["models.yaml"].as_str().unwrap().trim(),
        "[]"
    );
    deploy_ready(&fake, &d, 1);
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    assert_eq!(phase(&fake), "Ready");
    let st = fake.get(CR_PATH).unwrap()["status"].clone();
    assert_eq!(st["readyReplicas"], 1);
    let cat = fake.get(CM).unwrap()["data"]["models.yaml"]
        .as_str()
        .unwrap()
        .to_string();
    let models = nopsy_operator::catalog::from_yaml(&cat);
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].name, "exaone-3.5-32b");
    assert_eq!(models[0].max_model_len, 8192);
}

async fn ready_model(fake: &Fake, client: &kube::Client) -> Value {
    reconcile_once(&current(fake).await, client).await.unwrap();
    let wp = warmup_path(fake);
    fake.0.lock().unwrap().objects.get_mut(&wp).unwrap()["status"] = json!({"succeeded": 1});
    reconcile_once(&current(fake).await, client).await.unwrap();
    let d = fake.get(DEPLOY).unwrap();
    deploy_ready(fake, &d, 1);
    reconcile_once(&current(fake).await, client).await.unwrap();
    assert_eq!(phase(fake), "Ready");
    fake.get(DEPLOY).unwrap()
}

#[tokio::test]
async fn failed_warmup_keeps_old_deployment_and_catalog_and_marks_degraded() {
    let fake = Fake::default();
    fake.put(CR_PATH, cr_json(json!({})));
    let client = fake.client();
    let old = ready_model(&fake, &client).await;
    // 스펙 변경(새 해시) → 새 Warm-up Job.
    let mut cr = fake.get(CR_PATH).unwrap();
    cr["spec"]["engine"]["maxModelLen"] = json!(4096);
    fake.put(CR_PATH, cr);
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    assert_eq!(phase(&fake), "WarmingUp");
    let jobs: Vec<String> = fake
        .0
        .lock()
        .unwrap()
        .objects
        .keys()
        .filter(|k| k.contains("/jobs/"))
        .cloned()
        .collect();
    assert_eq!(jobs.len(), 2, "이전 해시 Job과 새 Job: {jobs:?}");
    let new_job = jobs
        .iter()
        .find(|j| **j != warmup_path_old(&jobs, &fake))
        .cloned()
        .unwrap();
    fake.0.lock().unwrap().objects.get_mut(&new_job).unwrap()["status"] = json!({"failed": 2, "conditions":[{"type":"Failed","status":"True","reason":"BackoffLimitExceeded","message":"Job has reached the specified backoff limit"}]});
    let m = fake.mark();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    assert!(
        !fake.writes_since(m).iter().any(|x| x.contains("deployments")),
        "기존 Deployment 불변"
    );
    assert_eq!(fake.get(DEPLOY).unwrap(), {
        let mut o = old.clone();
        o["status"] = fake.get(DEPLOY).unwrap()["status"].clone();
        o
    });
    let st = fake.get(CR_PATH).unwrap()["status"].clone();
    assert_eq!(st["phase"], "Degraded");
    assert!(st["message"].as_str().unwrap().contains("warm-up failed"));
    assert_eq!(st["readyReplicas"], 1);
    // 카탈로그는 이전 사양(8192) 유지.
    let cat = nopsy_operator::catalog::from_yaml(fake.get(CM).unwrap()["data"]["models.yaml"].as_str().unwrap());
    assert_eq!(cat[0].max_model_len, 8192);
}

/// 이전 해시의 Job 경로(= Deployment 어노테이션 해시의 앞 16자를 이름에 가진 것).
fn warmup_path_old(jobs: &[String], fake: &Fake) -> String {
    let h = fake.get(DEPLOY).unwrap()["spec"]["template"]["metadata"]["annotations"]["nopsy.ai/spec-hash"]
        .as_str()
        .unwrap()
        .to_string();
    jobs.iter().find(|j| j.ends_with(&h[..8])).cloned().unwrap()
}

#[tokio::test]
async fn stale_warmup_jobs_are_removed_once_ready() {
    let fake = Fake::default();
    fake.put(CR_PATH, cr_json(json!({})));
    let client = fake.client();
    ready_model(&fake, &client).await;
    // 이전 해시의 Job이 남아 있다고 가정.
    let mut stale = fake.get(&warmup_path(&fake)).unwrap();
    stale["metadata"]["name"] = json!("exaone-warmup-deadbeef");
    stale["metadata"]["labels"]["nopsy.ai/spec-hash"] = json!("deadbeefdeadbeef");
    fake.put(
        "/apis/batch/v1/namespaces/nopsy-serving/jobs/exaone-warmup-deadbeef",
        stale,
    );
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    assert!(
        fake.get("/apis/batch/v1/namespaces/nopsy-serving/jobs/exaone-warmup-deadbeef")
            .is_none()
    );
    assert!(fake.get(&warmup_path(&fake)).is_some(), "현재 해시 Job은 유지");
}

#[tokio::test]
async fn invalid_spec_sets_invalid_status_and_creates_nothing() {
    let fake = Fake::default();
    fake.put(CR_PATH, cr_json(json!({"engine": {"modelImpl":"transformers","maxModelLen":8192,"blockSize":12288,"maxNumBatchedTokens":128,"maxNumSeqs":4}})));
    let client = fake.client();
    let m = fake.mark();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let w = fake.writes_since(m);
    assert!(
        !w.iter()
            .any(|x| x.contains("jobs") || x.contains("deployments") || x.contains("persistentvolumeclaims")),
        "{w:?}"
    );
    let st = fake.get(CR_PATH).unwrap()["status"].clone();
    assert_eq!(st["phase"], "Invalid");
    assert!(st["message"].as_str().unwrap().contains("power of two"));
}

#[tokio::test]
async fn cleanup_on_delete_drops_catalog_entry_but_keeps_pvc() {
    let fake = Fake::default();
    fake.put(CR_PATH, cr_json(json!({})));
    let client = fake.client();
    ready_model(&fake, &client).await;
    assert_eq!(
        nopsy_operator::catalog::from_yaml(fake.get(CM).unwrap()["data"]["models.yaml"].as_str().unwrap()).len(),
        1
    );
    let cr = current(&fake).await;
    let m = fake.mark();
    cleanup(&cr, &client).await.unwrap();
    assert!(
        nopsy_operator::catalog::from_yaml(fake.get(CM).unwrap()["data"]["models.yaml"].as_str().unwrap()).is_empty(),
        "삭제되는 CR은 카탈로그에서 제거"
    );
    assert!(
        !fake.0.lock().unwrap().log[m..].iter().any(|(m, _)| m == "DELETE"),
        "cleanup은 아무것도 삭제하지 않는다(PVC 보존)"
    );
    assert!(fake.get(PVC).is_some());
}

#[tokio::test]
async fn scaling_replicas_updates_deployment_without_new_warmup() {
    let fake = Fake::default();
    fake.put(CR_PATH, cr_json(json!({})));
    let client = fake.client();
    ready_model(&fake, &client).await;
    let mut cr = fake.get(CR_PATH).unwrap();
    cr["spec"]["replicas"] = json!(3);
    fake.put(CR_PATH, cr);
    let m = fake.mark();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let w = fake.writes_since(m);
    assert!(
        w.iter().any(|x| x.contains("deployments")) && !w.iter().any(|x| x.contains("jobs/")),
        "{w:?}"
    );
    assert_eq!(fake.get(DEPLOY).unwrap()["spec"]["replicas"], 3);
    assert_eq!(phase(&fake), "WarmingUp");
    let _ = Phase::Ready;
}

const PD_CR_PATH: &str = "/apis/nopsy.ai/v1alpha1/namespaces/nopsy-serving/nopsymodels/minimax";
const PD_APPS: &str = "/apis/apps/v1/namespaces/nopsy-serving/deployments";
const PD_JOBS: &str = "/apis/batch/v1/namespaces/nopsy-serving/jobs";

fn pd_cr() -> Value {
    let mut v = cr_json(json!({}));
    v["metadata"]["name"] = json!("minimax");
    v["spec"] = serde_yaml::from_str(
        r#"
servedModelName: minimax-m2.7
source: { hfId: MiniMaxAI/MiniMax-M2.7, revision: abc123 }
task: chat
image: repo.rebellions.ai/rebellions/rbln-serve:0.12.1
npu: { product: RBLN-CR13, devicesPerReplica: 4 }
engine: { modelImpl: vllm, maxModelLen: 8192, blockSize: 4096, maxNumBatchedTokens: 512 }
compileCache: { storageClassName: rwx, size: 100Gi }
disaggregation:
  prefill: { replicas: 2, parallelism: { pipeline: 4 }, maxNumSeqs: 4 }
  decode: { replicas: 3, parallelism: { data: 4 }, maxNumSeqs: 1, expertParallel: true }
  router: { eppImage: epp:1, routingSidecarImage: sidecar:1 }
"#,
    )
    .unwrap();
    v
}

fn pd_warmups(fake: &Fake) -> Vec<String> {
    fake.0
        .lock()
        .unwrap()
        .objects
        .keys()
        .filter(|k| k.starts_with(PD_JOBS) && k.contains("-warmup-"))
        .cloned()
        .collect()
}

#[tokio::test]
async fn pd_roles_warm_up_independently_then_roll_out_and_pool_is_cataloged() {
    let fake = Fake::default();
    fake.put(PD_CR_PATH, pd_cr());
    let client = fake.client();
    let cur = || async { serde_json::from_value::<NopsyModel>(fake.get(PD_CR_PATH).unwrap()).unwrap() };
    reconcile_once(&cur().await, &client).await.unwrap();
    // 두 역할의 Warm-up이 각각 만들어지고, 라우터 리소스(InferencePool 등)도 적용된다. Deployment는 아직 없다.
    let jobs = pd_warmups(&fake);
    assert_eq!(jobs.len(), 2, "{jobs:?}");
    for (kind, name) in [
        ("inferencepools", "minimax"),
        ("gateways", "minimax-gateway"),
        ("httproutes", "minimax"),
    ] {
        assert!(
            fake.0
                .lock()
                .unwrap()
                .objects
                .keys()
                .any(|k| k.ends_with(&format!("/{kind}/{name}"))),
            "{kind}"
        );
    }
    assert!(fake.get(&format!("{PD_APPS}/minimax-prefill")).is_none());
    assert_eq!(fake.get(PD_CR_PATH).unwrap()["status"]["phase"], "WarmingUp");

    // prefill만 Warm-up 성공 → prefill Deployment만 롤아웃(decode는 대기).
    let pj = jobs.iter().find(|k| k.contains("-prefill-warmup-")).unwrap().clone();
    fake.0.lock().unwrap().objects.get_mut(&pj).unwrap()["status"] = json!({"succeeded": 1});
    reconcile_once(&cur().await, &client).await.unwrap();
    let pre = fake
        .get(&format!("{PD_APPS}/minimax-prefill"))
        .expect("prefill rollout");
    assert_eq!(pre["spec"]["replicas"], 2);
    assert!(fake.get(&format!("{PD_APPS}/minimax-decode")).is_none());

    // decode도 성공 → 두 Deployment. 한쪽만 Ready면 전체는 Ready가 아니다.
    let dj = pd_warmups(&fake)
        .into_iter()
        .find(|k| k.contains("-decode-warmup-"))
        .unwrap();
    fake.0.lock().unwrap().objects.get_mut(&dj).unwrap()["status"] = json!({"succeeded": 1});
    reconcile_once(&cur().await, &client).await.unwrap();
    let dec = fake.get(&format!("{PD_APPS}/minimax-decode")).expect("decode rollout");
    assert_eq!(dec["spec"]["replicas"], 3);
    let ready = |mut d: Value, n: i64| {
        d["status"] = json!({"readyReplicas": n, "updatedReplicas": n, "replicas": n});
        d
    };
    fake.put(&format!("{PD_APPS}/minimax-prefill"), ready(pre.clone(), 2));
    fake.put(&format!("{PD_APPS}/minimax-decode"), ready(dec.clone(), 1));
    reconcile_once(&cur().await, &client).await.unwrap();
    let st = fake.get(PD_CR_PATH).unwrap()["status"].clone();
    assert_eq!(st["phase"], "WarmingUp");
    assert_eq!(st["readyReplicas"], 1);
    fake.put(&format!("{PD_APPS}/minimax-decode"), ready(dec, 3));
    reconcile_once(&cur().await, &client).await.unwrap();
    assert_eq!(fake.get(PD_CR_PATH).unwrap()["status"]["phase"], "Ready");
    let cat = fake.get(CM).unwrap()["data"]["models.yaml"]
        .as_str()
        .unwrap()
        .to_string();
    let models = nopsy_operator::catalog::from_yaml(&cat);
    assert_eq!(
        models[0].pool_endpoint.as_deref(),
        Some("http://minimax-gateway-istio.nopsy-serving.svc.cluster.local:80")
    );
}

// ---------------------------------------------------------------- M7 자동 배치

const SLICES: &str = "/apis/resource.k8s.io/v1/resourceslices";
const CLAIMS: &str = "/apis/resource.k8s.io/v1/resourceclaims";
const CLAIM_TEMPLATES: &str = "/apis/resource.k8s.io/v1/namespaces/nopsy-serving/resourceclaimtemplates";

fn slice_json(node: &str, cards: usize, dpc: usize) -> Value {
    let devices: Vec<Value> = (0..cards * dpc)
        .map(|i| {
            json!({"name": format!("rbln{i}"), "attributes": {
                "productName": {"string": "RBLN-CA25"}, "sid": {"string": format!("{node}-card{}", i / dpc)}}})
        })
        .collect();
    json!({"apiVersion":"resource.k8s.io/v1","kind":"ResourceSlice","metadata":{"name":node},
           "spec":{"driver":"npu.rebellions.ai","nodeName":node,
                   "pool":{"name":node,"generation":1,"resourceSliceCount":1},"devices":devices}})
}

fn put_inventory(fake: &Fake, nodes: &[(&str, usize)]) {
    for (n, cards) in nodes {
        fake.put(&format!("{SLICES}/{n}"), slice_json(n, *cards, 4));
    }
}

fn put_claim(fake: &Fake, name: &str, node: &str, devices: &[&str], instance: &str) {
    let results: Vec<Value> = devices
        .iter()
        .map(|d| json!({"request":"npu","driver":"npu.rebellions.ai","pool":node,"device":d}))
        .collect();
    fake.put(
        &format!("{CLAIMS}/{name}"),
        json!({"apiVersion":"resource.k8s.io/v1","kind":"ResourceClaim",
               "metadata":{"name":name,"namespace":NS,"labels":{"nopsy.ai/placement-instance":instance}},
               "spec":{"devices":{"requests":[]}},
               "status":{"allocation":{"devices":{"results":results}}}}),
    );
}

/// 32B INT8(카드 1장에 들어감), replicas 2, auto.
fn auto_cr(extra: Value) -> Value {
    let mut c = cr_json(json!({
        "replicas": 2,
        "npu": {"product": "RBLN-CA25", "devicesPerReplica": 1},
        "placement": {"mode": "auto", "profile": {"paramsB": 32, "weightDtype": "int8", "kvBytesPerToken": 262144, "minConcurrentSeqs": 4}},
    }));
    for (k, v) in extra.as_object().into_iter().flatten() {
        c["spec"][k] = v.clone();
    }
    c
}

fn all_jobs(fake: &Fake) -> Vec<String> {
    fake.0
        .lock()
        .unwrap()
        .objects
        .keys()
        .filter(|k| k.contains("/jobs/"))
        .cloned()
        .collect()
}

fn placement(fake: &Fake) -> Value {
    fake.get(CR_PATH).unwrap()["status"]["placement"].clone()
}

fn set_job_status(fake: &Fake, path: &str, st: Value) {
    fake.0.lock().unwrap().objects.get_mut(path).unwrap()["status"] = st;
}

fn claim_template_names(fake: &Fake) -> Vec<String> {
    fake.0
        .lock()
        .unwrap()
        .objects
        .keys()
        .filter_map(|k| k.strip_prefix(&format!("{CLAIM_TEMPLATES}/")).map(String::from))
        .collect()
}

#[tokio::test]
async fn auto_first_reconcile_selects_top_candidate_and_warms_up_with_pinned_claim() {
    let fake = Fake::default();
    fake.put(CR_PATH, auto_cr(json!({})));
    put_inventory(&fake, &[("n1", 4), ("n2", 4)]);
    let client = fake.client();
    let m = fake.mark();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let w = fake.writes_since(m);
    assert!(!w.iter().any(|x| x.contains("deployments")), "{w:?}");
    assert_eq!(phase(&fake), "WarmingUp");
    let pl = placement(&fake);
    assert_eq!(pl["selected"]["groupSize"], 4);
    assert_eq!(pl["selected"]["replicas"], 2);
    assert_eq!(pl["selected"]["spansCards"], false);
    assert_eq!(pl["conditions"][0]["type"], "Placed");
    // 카드 고정 claim 템플릿(핀 해시 접미)과 Warm-up Job.
    let names = claim_template_names(&fake);
    assert_eq!(names.len(), 1);
    assert!(names[0].starts_with("exaone-npu-"), "{names:?}");
    let claim = fake.get(&format!("{CLAIM_TEMPLATES}/{}", names[0])).unwrap();
    let cel = claim["spec"]["spec"]["devices"]["requests"][0]["exactly"]["selectors"][0]["cel"]["expression"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(cel.contains("sid in [") && cel.contains("n1-card0"), "{cel}");
    assert_eq!(all_jobs(&fake).len(), 1);
}

#[tokio::test]
async fn auto_without_inventory_is_pending_with_reasons_and_creates_nothing() {
    let fake = Fake::default();
    fake.put(CR_PATH, auto_cr(json!({})));
    let client = fake.client();
    let m = fake.mark();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    assert_eq!(phase(&fake), "Pending");
    let msg = fake.get(CR_PATH).unwrap()["status"]["message"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        msg.contains("no placement candidate") && msg.contains("재고 없음"),
        "{msg}"
    );
    let w = fake.writes_since(m);
    assert!(
        !w.iter()
            .any(|x| x.contains("jobs") || x.contains("deployments") || x.contains("resourceclaimtemplates")),
        "{w:?}"
    );
    // 재고가 생기면 다음 조정에서 배치된다.
    put_inventory(&fake, &[("n1", 4)]);
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    assert_eq!(phase(&fake), "WarmingUp");
    assert_eq!(placement(&fake)["selected"]["groupSize"], 4);
}

#[tokio::test]
async fn auto_warmup_failure_tries_next_candidates_then_degrades() {
    let fake = Fake::default();
    fake.put(CR_PATH, auto_cr(json!({})));
    put_inventory(&fake, &[("n1", 4), ("n2", 4)]);
    let client = fake.client();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let failed = json!({"failed": 2, "conditions":[{"type":"Failed","status":"True","reason":"BackoffLimitExceeded","message":"OOM"}]});
    let mut seen_sizes = vec![placement(&fake)["selected"]["groupSize"].as_u64().unwrap()];
    for _ in 0..2 {
        let job = all_jobs(&fake)
            .into_iter()
            .find(|j| fake.get(j).unwrap()["status"].is_null())
            .unwrap();
        set_job_status(&fake, &job, failed.clone());
        reconcile_once(&current(&fake).await, &client).await.unwrap();
        seen_sizes.push(placement(&fake)["selected"]["groupSize"].as_u64().unwrap());
    }
    assert_eq!(seen_sizes, vec![4, 8, 16], "후보 순서대로 해시(=Job)가 바뀐다");
    assert_eq!(all_jobs(&fake).len(), 3);
    assert_eq!(phase(&fake), "WarmingUp");
    // 마지막 후보도 실패 → 소진 → Degraded, 새 Job 없음.
    let job = all_jobs(&fake)
        .into_iter()
        .find(|j| fake.get(j).unwrap()["status"].is_null())
        .unwrap();
    set_job_status(&fake, &job, failed);
    let m = fake.mark();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    assert_eq!(phase(&fake), "Degraded");
    let st = fake.get(CR_PATH).unwrap()["status"].clone();
    assert!(st["message"].as_str().unwrap().contains("exhausted"), "{st}");
    assert_eq!(st["placement"]["failedSizes"], json!([4, 8, 16]));
    assert!(
        !fake
            .writes_since(m)
            .iter()
            .any(|x| x.contains("jobs") || x.contains("deployments"))
    );
    assert_eq!(all_jobs(&fake).len(), 3);
}

#[tokio::test]
async fn auto_ready_records_warmup_measure_and_is_sticky() {
    let fake = Fake::default();
    fake.put(CR_PATH, auto_cr(json!({})));
    put_inventory(&fake, &[("n1", 4), ("n2", 4)]);
    let client = fake.client();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let job = all_jobs(&fake).remove(0);
    let job_name = job.rsplit('/').next().unwrap().to_string();
    set_job_status(&fake, &job, json!({"succeeded": 1}));
    // Warm-up Pod의 종료 메시지(TTFT·ITL).
    fake.put(
        "/api/v1/namespaces/nopsy-serving/pods/warm-1",
        json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":"warm-1","namespace":NS,"labels":{"job-name":job_name}},
               "status":{"containerStatuses":[{"name":"vllm","image":"x","imageID":"x","ready":false,"restartCount":0,
                  "state":{"terminated":{"exitCode":0,"message":"ttft_ms=310.0 itl_ms=22.50"}}}]}}),
    );
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let d = fake.get(DEPLOY).expect("deployment");
    assert_eq!(d["spec"]["replicas"], 2);
    let tmpl = d["spec"]["template"]["spec"].clone();
    assert!(tmpl["affinity"]["nodeAffinity"].is_object());
    deploy_ready(&fake, &d, 2);
    // 재고가 완전히 바뀌어도(노드 1개만 남아도) 선택은 유지된다.
    fake.0.lock().unwrap().objects.remove(&format!("{SLICES}/n2"));
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    assert_eq!(phase(&fake), "Ready");
    let pl = placement(&fake);
    assert_eq!(pl["selected"]["replicas"], 2);
    let att = &pl["attempts"][0];
    assert_eq!(
        (
            att["outcome"].as_str().unwrap(),
            att["warmupTtftMs"].as_f64().unwrap(),
            att["warmupItlMs"].as_f64().unwrap()
        ),
        ("warm-up ok", 310.0, 22.5)
    );
    assert_eq!(pl["attempts"].as_array().unwrap().len(), 1, "중복 기록 없음");
}

#[tokio::test]
async fn auto_allocation_mismatch_is_reported_in_conditions() {
    let fake = Fake::default();
    fake.put(CR_PATH, auto_cr(json!({})));
    put_inventory(&fake, &[("n1", 4)]);
    let client = fake.client();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let sel_cards: Vec<String> = placement(&fake)["selected"]["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();
    // 계획에 없는 카드가 아니라, 4칩 그룹 대신 2칩만 할당된 claim.
    put_claim(&fake, "c1", "n1", &["rbln0", "rbln1"], "nopsy-serving.exaone");
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let conds = placement(&fake)["conditions"].clone();
    let alloc = conds
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["type"] == "Allocated")
        .unwrap()
        .clone();
    assert_eq!(alloc["status"], "False", "{sel_cards:?} {conds}");
    assert!(alloc["message"].as_str().unwrap().contains("allocated 2 devices"));
    // 계획과 같은 할당이면 일치.
    put_claim(
        &fake,
        "c1",
        "n1",
        &["rbln0", "rbln1", "rbln2", "rbln3"],
        "nopsy-serving.exaone",
    );
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let alloc = placement(&fake)["conditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["type"] == "Allocated")
        .unwrap()
        .clone();
    assert_eq!(alloc["status"], "True");
}

#[tokio::test]
async fn auto_move_request_rolls_out_new_cards_first_and_old_pins_survive_until_ready() {
    let fake = Fake::default();
    fake.put(CR_PATH, auto_cr(json!({"replicas": 1})));
    put_inventory(&fake, &[("n1", 4), ("n2", 4)]);
    let client = fake.client();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let job = all_jobs(&fake).remove(0);
    set_job_status(&fake, &job, json!({"succeeded": 1}));
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let d = fake.get(DEPLOY).unwrap();
    deploy_ready(&fake, &d, 1);
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    assert_eq!(phase(&fake), "Ready");
    let old_claim = claim_template_names(&fake);
    assert_eq!(old_claim.len(), 1);
    let from = placement(&fake)["selected"]["cards"][0].as_str().unwrap().to_string();
    let to = if from == "n2-card3" { "n2-card2" } else { "n2-card3" };
    // 이동 요청.
    let mut cr = fake.get(CR_PATH).unwrap();
    cr["metadata"]["annotations"] =
        json!({"nopsy.ai/placement-move": json!({"revision": 1, "cards": [to]}).to_string()});
    fake.put(CR_PATH, {
        let mut c = cr.clone();
        c["status"] = fake.get(CR_PATH).unwrap()["status"].clone();
        c
    });
    let m = fake.mark();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let w = fake.writes_since(m);
    assert!(
        !w.iter().any(|x| x.starts_with("DELETE")),
        "새 위치가 Ready가 되기 전에는 아무것도 지우지 않는다: {w:?}"
    );
    let pl = placement(&fake);
    assert_eq!((pl["moving"].as_bool(), pl["revision"].as_u64()), (Some(true), Some(1)));
    assert_eq!(pl["selected"]["cards"][0], to);
    assert_eq!(pl["selected"]["nodes"][0], "n2");
    let d = fake.get(DEPLOY).unwrap();
    assert_eq!(d["spec"]["strategy"]["rollingUpdate"]["maxSurge"], 1);
    assert_eq!(d["spec"]["strategy"]["rollingUpdate"]["maxUnavailable"], 0);
    let names = claim_template_names(&fake);
    assert_eq!(names.len(), 2, "옛 핀 claim 유지 + 새 핀 claim: {names:?}");
    // 롤아웃 진행 중(새 템플릿 Pod 아직 없음) → 이동 중 유지, 옛 claim 유지.
    fake.put(DEPLOY, {
        let mut x = d.clone();
        x["status"] = json!({"readyReplicas": 1, "updatedReplicas": 0, "replicas": 2});
        x
    });
    let m = fake.mark();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    assert_eq!(placement(&fake)["moving"], true);
    assert!(!fake.writes_since(m).iter().any(|x| x.starts_with("DELETE")));
    // 새 Pod Ready → 이동 완료, 옛 claim 정리.
    deploy_ready(&fake, &d, 1);
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    assert_eq!(phase(&fake), "Ready");
    assert_eq!(placement(&fake)["moving"], false);
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    let names = claim_template_names(&fake);
    assert_eq!(names.len(), 1);
    assert_ne!(names, old_claim);
    // 같은 요청(리비전 1)을 다시 처리하지 않는다.
    let m = fake.mark();
    reconcile_once(&current(&fake).await, &client).await.unwrap();
    assert_eq!(placement(&fake)["moving"], false);
    let _ = m;
    // 컴파일 캐시 재사용: 이동은 spec 해시를 바꾸지 않아 새 Warm-up Job이 없다.
    assert_eq!(all_jobs(&fake).len(), 1);
}

#[tokio::test]
async fn auto_waiting_model_triggers_defrag_move_request_only_when_enabled() {
    use nopsy_operator::defrag::DefragConfig;
    let fake = Fake::default();
    // CA25 카드 분할 허용(관리자 사양표 덮어쓰기), n1: 카드 2장.
    fake.put(
        "/api/v1/namespaces/nopsy-serving/configmaps/nopsy-placement-specs",
        json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"nopsy-placement-specs"},
               "data":{"products.yaml":"- {product: RBLN-CA25, devicesPerCard: 4, deviceMemoryGib: 16.0, allowCardSplit: true, dtypes: [fp16, bf16, int8]}\n"}}),
    );
    put_inventory(&fake, &[("n1", 2)]);
    put_claim(&fake, "c-a", "n1", &["rbln0"], "nopsy-serving.small-a");
    put_claim(&fake, "c-b", "n1", &["rbln4"], "nopsy-serving.small-b");
    let small = |name: &str, card: &str| {
        let mut c = auto_cr(json!({"replicas": 1}));
        c["metadata"]["name"] = json!(name);
        c["status"] = json!({"phase": "Ready", "placement": {"specKey": "x", "revision": 0,
            "selected": {"product": "RBLN-CA25", "groupSize": 1, "replicas": 1, "spansCards": false,
                         "cards": [card], "nodes": ["n1"], "rationale": "r"}}});
        c
    };
    let base = "/apis/nopsy.ai/v1alpha1/namespaces/nopsy-serving/nopsymodels";
    fake.put(&format!("{base}/small-a"), small("small-a", "n1-card0"));
    fake.put(&format!("{base}/small-b"), small("small-b", "n1-card1"));
    // 대기 모델: 40B INT8 → 4칩 그룹(카드 1장 전체)이 필요한데 빈 카드가 없다.
    let mut big = auto_cr(json!({"replicas": 1}));
    big["spec"]["placement"]["profile"]["paramsB"] = json!(40);
    big["metadata"]["name"] = json!("big"); // 전역 지표 레지스트리를 다른 테스트와 공유하므로 고유 이름을 쓴다.
    let big_path = format!("{base}/big");
    fake.put(&big_path, big);
    let load = |f: &Fake| -> NopsyModel { serde_json::from_value(f.get(&format!("{base}/big")).unwrap()).unwrap() };
    let client = fake.client();
    // 스위치 꺼짐(기본): 계획만 하고 어노테이션은 쓰지 않는다.
    reconcile_once_with(&load(&fake), &client, &DefragConfig::default())
        .await
        .unwrap();
    assert_eq!(fake.get(&big_path).unwrap()["status"]["phase"], "Pending");
    assert!(fake.get(&format!("{base}/small-a")).unwrap()["metadata"]["annotations"].is_null());
    assert!(
        nopsy_operator::metrics::global()
            .render()
            .contains(r#"nopsy_placement_defrag_moves_planned{model="big",namespace="nopsy-serving"} 1"#)
    );
    // 스위치 켜짐: 한 모델만 새 카드로 이동 요청.
    let cfg = DefragConfig {
        enabled: true,
        ..DefragConfig::default()
    };
    reconcile_once_with(&load(&fake), &client, &cfg).await.unwrap();
    let a = fake.get(&format!("{base}/small-a")).unwrap()["metadata"]["annotations"]["nopsy.ai/placement-move"].clone();
    let b = fake.get(&format!("{base}/small-b")).unwrap()["metadata"]["annotations"]["nopsy.ai/placement-move"].clone();
    assert_eq!((a.is_string(), b.is_null()), (true, true), "{a} {b}");
    let req: Value = serde_json::from_str(a.as_str().unwrap()).unwrap();
    assert_eq!(req, json!({"revision": 1, "cards": ["n1-card1"]}));
}

#[tokio::test]
async fn defrag_yaml_in_configmap_overrides_env_while_absent_uses_default() {
    let fake = Fake::default();
    put_inventory(&fake, &[("n1", 2)]);
    put_claim(&fake, "c-a", "n1", &["rbln0"], "nopsy-serving.small-a2");
    put_claim(&fake, "c-b", "n1", &["rbln4"], "nopsy-serving.small-b2");
    let small = |name: &str, card: &str| {
        let mut c = auto_cr(json!({"replicas": 1}));
        c["metadata"]["name"] = json!(name);
        c["status"] = json!({"phase": "Ready", "placement": {"specKey": "x", "revision": 0,
            "selected": {"product": "RBLN-CA25", "groupSize": 1, "replicas": 1, "spansCards": false,
                         "cards": [card], "nodes": ["n1"], "rationale": "r"}}});
        c
    };
    let base = "/apis/nopsy.ai/v1alpha1/namespaces/nopsy-serving/nopsymodels";
    fake.put(&format!("{base}/small-a2"), small("small-a2", "n1-card0"));
    fake.put(&format!("{base}/small-b2"), small("small-b2", "n1-card1"));
    let mut big = auto_cr(json!({"replicas": 1}));
    big["spec"]["placement"]["profile"]["paramsB"] = json!(40);
    big["metadata"]["name"] = json!("big-cm");
    let big_path = format!("{base}/big-cm");
    fake.put(&big_path, big);
    let load = |f: &Fake| -> NopsyModel { serde_json::from_value(f.get(&big_path).unwrap()).unwrap() };
    let client = fake.client();

    // 1. defrag.yaml 없음(환경변수도 기본 off) → reconcile_once는 이동 어노테이션을 쓰지 않는다.
    fake.put(
        "/api/v1/namespaces/nopsy-serving/configmaps/nopsy-placement-specs",
        json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"nopsy-placement-specs"},
               "data":{"products.yaml":"- {product: RBLN-CA25, devicesPerCard: 4, deviceMemoryGib: 16.0, allowCardSplit: true, dtypes: [fp16, bf16, int8]}\n"}}),
    );
    reconcile_once(&load(&fake), &client).await.unwrap();
    assert!(fake.get(&format!("{base}/small-a2")).unwrap()["metadata"]["annotations"].is_null());

    // 2. defrag.yaml(enabled: true) 추가 → 환경변수가 꺼져 있어도 ConfigMap이 우선해 이동 어노테이션 기록!
    fake.put(
        "/api/v1/namespaces/nopsy-serving/configmaps/nopsy-placement-specs",
        json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"nopsy-placement-specs"},
               "data":{
                   "products.yaml":"- {product: RBLN-CA25, devicesPerCard: 4, deviceMemoryGib: 16.0, allowCardSplit: true, dtypes: [fp16, bf16, int8]}\n",
                   "defrag.yaml":"enabled: true\nmaxMoves: 1\nminAvailable: 1\n"
               }}),
    );
    reconcile_once(&load(&fake), &client).await.unwrap();
    let a =
        fake.get(&format!("{base}/small-a2")).unwrap()["metadata"]["annotations"]["nopsy.ai/placement-move"].clone();
    assert!(a.is_string(), "expected defrag.yaml to enable move request, got {a}");
}

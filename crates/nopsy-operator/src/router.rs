//! P/D 분리 라우터 리소스(M6): llm-d EPP + Gateway API Inference Extension `InferencePool` + Gateway/HTTPRoute.
//!
//! 순수 함수이며 결과는 `apiVersion`/`kind`/`metadata`를 가진 JSON 오브젝트다(CRD 타입이 `k8s-openapi`에 없으므로).
//! 구성은 Rebellions 코딩 어시스턴트 기준 설계(llm-d EPP + routing sidecar)를 따른다. DESIGN.md "P/D" 절의 가정 참조.

use std::collections::BTreeMap;

use kube::Resource;
use serde_json::{Value, json};

use crate::args::PORT;
use crate::crd::{Disaggregation, NopsyModel};
use crate::render::MANAGED_BY;

const EPP_GRPC_PORT: u16 = 9002;
const EPP_HEALTH_PORT: u16 = 9003;
const EPP_METRICS_PORT: u16 = 9090;

/// `gateway`가 논리 엔드포인트로 호출할 풀 진입점. Istio는 Gateway마다 `<gateway>-istio` Service를 만든다.
pub fn pool_endpoint(cr: &str, ns: &str, d: &Disaggregation) -> String {
    d.router
        .endpoint_url
        .clone()
        .unwrap_or_else(|| format!("http://{cr}-gateway-istio.{ns}.svc.cluster.local:80"))
}

fn obj(api: &str, kind: &str, name: &str, ns: &str, labels: &BTreeMap<String, String>, owner: &Value) -> Value {
    json!({
        "apiVersion": api,
        "kind": kind,
        "metadata": {
            "name": name,
            "namespace": ns,
            "labels": labels,
            "ownerReferences": [owner],
        },
    })
}

/// 플러그인 구성은 기준 설계의 `pd-epp-config`와 동일한 구성(가중치 포함)이다.
fn epp_config(nm: &NopsyModel, d: &Disaggregation) -> String {
    let spec = &nm.spec;
    let block = spec
        .engine
        .kv_cache
        .sub_block_size
        .or(spec.engine.max_num_batched_tokens)
        .unwrap_or(512);
    format!(
        "apiVersion: llm-d.ai/v1
kind: EndpointPickerConfig
plugins:
  - type: prefill-filter
  - type: decode-filter
  - type: approx-prefix-cache-producer
    parameters:
      autoTune: true
      blockSizeTokens: {block}
      lruCapacityPerServer: 1024
      maxPrefixTokensToMatch: {max_len}
  - type: prefix-cache-scorer
  - type: queue-scorer
  - type: max-score-picker
  - type: prefix-based-pd-decider
    parameters:
      nonCachedTokens: {non_cached}
  - type: disagg-profile-handler
    parameters:
      deciders:
        prefill: prefix-based-pd-decider
schedulingProfiles:
  - name: prefill
    plugins:
      - pluginRef: prefill-filter
      - pluginRef: max-score-picker
      - pluginRef: prefix-cache-scorer
        weight: 2
      - pluginRef: queue-scorer
        weight: 1
  - name: decode
    plugins:
      - pluginRef: decode-filter
      - pluginRef: max-score-picker
      - pluginRef: prefix-cache-scorer
        weight: 2
      - pluginRef: queue-scorer
        weight: 1
",
        max_len = spec.engine.max_model_len,
        non_cached = d.router.non_cached_tokens,
    )
}

pub fn render(nm: &NopsyModel, d: &Disaggregation, ns: &str) -> Vec<Value> {
    let cr = nm.metadata.name.clone().unwrap_or_default();
    let model = nm.spec.served_model_name.clone();
    let owner = nm
        .controller_owner_ref(&())
        .map(|o| serde_json::to_value(o).expect("owner ref"))
        .unwrap_or(Value::Null);
    let labels = |extra: &[(&str, &str)]| -> BTreeMap<String, String> {
        let mut l: BTreeMap<String, String> = [
            ("app.kubernetes.io/managed-by", MANAGED_BY),
            ("nopsy.ai/model", model.as_str()),
            ("app.kubernetes.io/instance", cr.as_str()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        l.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        l
    };
    let epp = format!("{cr}-epp");
    let gw = format!("{cr}-gateway");
    let epp_labels = [("app.kubernetes.io/component", "epp")];
    // EPP는 서빙 엔드포인트가 아니므로 `nopsy.ai/model` 라벨을 Pod에 붙이지 않는다(telemetry·풀 오인 방지).
    let epp_pod_labels: BTreeMap<String, String> = BTreeMap::from([
        ("app.kubernetes.io/managed-by".to_string(), MANAGED_BY.to_string()),
        ("app.kubernetes.io/instance".to_string(), cr.clone()),
        ("app.kubernetes.io/component".to_string(), "epp".to_string()),
    ]);
    let mut out: Vec<Value> = Vec::new();

    let mut sa = obj("v1", "ServiceAccount", &epp, ns, &labels(&epp_labels), &owner);
    sa["metadata"]["name"] = json!(epp);
    out.push(sa);

    let mut role = obj(
        "rbac.authorization.k8s.io/v1",
        "Role",
        &epp,
        ns,
        &labels(&epp_labels),
        &owner,
    );
    role["rules"] = json!([
        {"apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list", "watch"]},
        {"apiGroups": ["inference.networking.k8s.io", "inference.networking.x-k8s.io"],
         "resources": ["inferencepools", "inferenceobjectives", "inferencemodelrewrites"],
         "verbs": ["get", "list", "watch"]},
        {"apiGroups": [""], "resources": ["events"], "verbs": ["create", "patch"]},
    ]);
    out.push(role);

    let mut rb = obj(
        "rbac.authorization.k8s.io/v1",
        "RoleBinding",
        &epp,
        ns,
        &labels(&epp_labels),
        &owner,
    );
    rb["roleRef"] = json!({"apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": epp});
    rb["subjects"] = json!([{"kind": "ServiceAccount", "name": epp, "namespace": ns}]);
    out.push(rb);

    let mut cm = obj(
        "v1",
        "ConfigMap",
        &format!("{epp}-config"),
        ns,
        &labels(&epp_labels),
        &owner,
    );
    cm["data"] = json!({"epp.yaml": epp_config(nm, d)});
    out.push(cm);

    let mut dep = obj("apps/v1", "Deployment", &epp, ns, &labels(&epp_labels), &owner);
    dep["spec"] = json!({
        "replicas": 1,
        "selector": {"matchLabels": epp_pod_labels},
        "template": {
            "metadata": {"labels": epp_pod_labels},
            "spec": {
                "serviceAccountName": epp,
                "containers": [{
                    "name": "epp",
                    "image": d.router.epp_image,
                    "args": [
                        "--pool-name", cr,
                        "--pool-namespace", ns,
                        "--config-file", "/config/epp.yaml",
                        "--grpc-port", EPP_GRPC_PORT.to_string(),
                        "--grpc-health-port", EPP_HEALTH_PORT.to_string(),
                    ],
                    "ports": [
                        {"name": "grpc", "containerPort": EPP_GRPC_PORT},
                        {"name": "health", "containerPort": EPP_HEALTH_PORT},
                        {"name": "metrics", "containerPort": EPP_METRICS_PORT},
                    ],
                    "livenessProbe": {"grpc": {"port": EPP_HEALTH_PORT, "service": "inference-extension"}, "periodSeconds": 10},
                    "readinessProbe": {"grpc": {"port": EPP_HEALTH_PORT, "service": "inference-extension"}, "periodSeconds": 2},
                    "volumeMounts": [{"name": "config", "mountPath": "/config", "readOnly": true}],
                }],
                "volumes": [{"name": "config", "configMap": {"name": format!("{epp}-config")}}],
            },
        },
    });
    out.push(dep);

    let mut svc = obj("v1", "Service", &epp, ns, &labels(&epp_labels), &owner);
    svc["spec"] = json!({
        "selector": epp_pod_labels,
        "ports": [{"name": "grpc-ext-proc", "port": EPP_GRPC_PORT, "targetPort": EPP_GRPC_PORT, "appProtocol": "http2"}],
    });
    out.push(svc);

    // 풀은 prefill·decode 두 역할의 서빙 Pod를 모두 고른다(역할 구분은 EPP 필터가 `llm-d.ai/role`로 한다).
    let mut pool = obj(
        "inference.networking.k8s.io/v1",
        "InferencePool",
        &cr,
        ns,
        &labels(&[]),
        &owner,
    );
    pool["spec"] = json!({
        "selector": {"matchLabels": labels(&[])},
        "targetPorts": [{"number": PORT}],
        "endpointPickerRef": {
            "name": epp,
            "kind": "Service",
            "port": {"number": EPP_GRPC_PORT},
            "failureMode": "FailOpen",
        },
    });
    out.push(pool);

    let mut gateway = obj("gateway.networking.k8s.io/v1", "Gateway", &gw, ns, &labels(&[]), &owner);
    gateway["spec"] = json!({
        "gatewayClassName": d.router.gateway_class_name,
        "listeners": [{"name": "http", "port": 80, "protocol": "HTTP", "allowedRoutes": {"namespaces": {"from": "Same"}}}],
    });
    out.push(gateway);

    let mut route = obj(
        "gateway.networking.k8s.io/v1",
        "HTTPRoute",
        &cr,
        ns,
        &labels(&[]),
        &owner,
    );
    route["spec"] = json!({
        "parentRefs": [{"name": gw}],
        "rules": [{
            "backendRefs": [{"group": "inference.networking.k8s.io", "kind": "InferencePool", "name": cr}],
            "matches": [{"path": {"type": "PathPrefix", "value": "/"}}],
            "timeouts": {"request": "0s", "backendRequest": "0s"},
        }],
    });
    out.push(route);

    if d.router.gateway_class_name == "istio" {
        // Istio는 EPP ext-proc(gRPC, 자체 서명 TLS)에 대해 검증을 끄도록 요구한다.
        let mut dr = obj(
            "networking.istio.io/v1",
            "DestinationRule",
            &epp,
            ns,
            &labels(&epp_labels),
            &owner,
        );
        dr["spec"] = json!({
            "host": format!("{epp}.{ns}.svc.cluster.local"),
            "trafficPolicy": {"tls": {"mode": "SIMPLE", "insecureSkipVerify": true}},
        });
        out.push(dr);
    }
    out
}

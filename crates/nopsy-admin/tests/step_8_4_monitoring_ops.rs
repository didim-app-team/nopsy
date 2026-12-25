mod support;

use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use futures::StreamExt;
use nopsy_admin::monitoring::spawn_background;
use nopsy_common::CircuitEvent;
use serde_json::json;
use support::{ADMIN_TOKEN, NS, TestEnv};
use tower::ServiceExt;

const T0: u64 = 1_798_156_800_000;

const GW_REP1_S1: &str = r#"
# TYPE nopsy_requests_total counter
nopsy_requests_total{tenant_id="ten_a",task="chat",model="exaone",protocol="openai_chat",status_class="2xx",cache_status="MISS"} 100
nopsy_requests_total{tenant_id="ten_a",task="chat",model="exaone",protocol="openai_chat",status_class="2xx",cache_status="HIT_L1"} 20
nopsy_requests_total{tenant_id="ten_b",task="embedding",model="bge-m3",protocol="openai_embed",status_class="5xx",cache_status="BYPASS"} 10
nopsy_tokens_total{tenant_id="ten_a",task="chat",model="exaone",type="prompt"} 1000
nopsy_tokens_total{tenant_id="ten_a",task="chat",model="exaone",type="completion"} 500
nopsy_request_duration_seconds_bucket{task="chat",model="exaone",protocol="openai_chat",le="0.1"} 10
nopsy_request_duration_seconds_bucket{task="chat",model="exaone",protocol="openai_chat",le="0.5"} 50
nopsy_request_duration_seconds_bucket{task="chat",model="exaone",protocol="openai_chat",le="1.0"} 100
nopsy_request_duration_seconds_bucket{task="chat",model="exaone",protocol="openai_chat",le="+Inf"} 100
nopsy_request_duration_seconds_count{task="chat",model="exaone",protocol="openai_chat"} 100
nopsy_ttft_seconds_bucket{model="exaone",le="0.05"} 50
nopsy_ttft_seconds_bucket{model="exaone",le="0.1"} 100
nopsy_ttft_seconds_bucket{model="exaone",le="+Inf"} 100
nopsy_ttft_seconds_count{model="exaone"} 100
nopsy_guardrail_actions_total{stage="input",action="ALLOW"} 90
nopsy_guardrail_actions_total{stage="input",action="BLOCKED"} 10
nopsy_quota_rejections_total{tenant_id="ten_a",reason="rpm"} 5
nopsy_model_fallbacks_total{from_model="exaone",to_model="llama"} 2
nopsy_inflight_streams{tenant_id="ten_a"} 3
"#;

const GW_REP1_S2: &str = r#"
nopsy_requests_total{tenant_id="ten_a",task="chat",model="exaone",protocol="openai_chat",status_class="2xx",cache_status="MISS"} 112
nopsy_requests_total{tenant_id="ten_a",task="chat",model="exaone",protocol="openai_chat",status_class="2xx",cache_status="HIT_L1"} 24
nopsy_requests_total{tenant_id="ten_b",task="embedding",model="bge-m3",protocol="openai_embed",status_class="5xx",cache_status="BYPASS"} 14
nopsy_tokens_total{tenant_id="ten_a",task="chat",model="exaone",type="prompt"} 1300
nopsy_tokens_total{tenant_id="ten_a",task="chat",model="exaone",type="completion"} 700
nopsy_request_duration_seconds_bucket{task="chat",model="exaone",protocol="openai_chat",le="0.1"} 15
nopsy_request_duration_seconds_bucket{task="chat",model="exaone",protocol="openai_chat",le="0.5"} 65
nopsy_request_duration_seconds_bucket{task="chat",model="exaone",protocol="openai_chat",le="1.0"} 120
nopsy_request_duration_seconds_bucket{task="chat",model="exaone",protocol="openai_chat",le="+Inf"} 120
nopsy_request_duration_seconds_count{task="chat",model="exaone",protocol="openai_chat"} 120
nopsy_ttft_seconds_bucket{model="exaone",le="0.05"} 60
nopsy_ttft_seconds_bucket{model="exaone",le="0.1"} 120
nopsy_ttft_seconds_bucket{model="exaone",le="+Inf"} 120
nopsy_ttft_seconds_count{model="exaone"} 120
nopsy_guardrail_actions_total{stage="input",action="ALLOW"} 108
nopsy_guardrail_actions_total{stage="input",action="BLOCKED"} 12
nopsy_quota_rejections_total{tenant_id="ten_a",reason="rpm"} 10
nopsy_model_fallbacks_total{from_model="exaone",to_model="llama"} 7
nopsy_inflight_streams{tenant_id="ten_a"} 4
"#;

const GW_REP2_S1: &str = r#"
nopsy_requests_total{tenant_id="ten_a",task="chat",model="exaone",protocol="openai_chat",status_class="2xx",cache_status="HIT_L2"} 10
nopsy_inflight_streams{tenant_id="ten_b"} 2
"#;

const GW_REP2_S2: &str = r#"
nopsy_requests_total{tenant_id="ten_a",task="chat",model="exaone",protocol="openai_chat",status_class="2xx",cache_status="HIT_L2"} 15
nopsy_inflight_streams{tenant_id="ten_b"} 5
"#;

const TELEM_S1: &str = r#"
rbln_npu_utilization{endpoint_id="ep-0",model="exaone",device="rbln0",uuid="u-0"} 82.5
rbln_npu_temperature_celsius{endpoint_id="ep-0",model="exaone",device="rbln0",uuid="u-0"} 61.0
rbln_npu_power_watts{endpoint_id="ep-0",model="exaone",device="rbln0",uuid="u-0"} 135.0
rbln_npu_memory_used_bytes{endpoint_id="ep-0",model="exaone",device="rbln0",uuid="u-0"} 8589934592
rbln_npu_memory_total_bytes{endpoint_id="ep-0",model="exaone",device="rbln0",uuid="u-0"} 17179869184
rbln_npu_up{endpoint_id="ep-0",model="exaone",device="rbln0",uuid="u-0"} 1
nopsy_endpoint_queue_waiting{endpoint_id="ep-0",model="exaone"} 3
nopsy_endpoint_kv_cache_usage_percent{endpoint_id="ep-0",model="exaone"} 55.5
nopsy_endpoint_routing_state{endpoint_id="ep-0",model="exaone",state="HEALTHY"} 1
nopsy_endpoint_routing_state{endpoint_id="ep-0",model="exaone",state="DEGRADED"} 0
nopsy_endpoint_routing_state{endpoint_id="ep-0",model="exaone",state="CIRCUIT_OPEN"} 0
"#;

const OP_S1: &str = r#"
nopsy_placement_group_size{namespace="nopsy-serving",model="exaone"} 4
nopsy_placement_replicas{namespace="nopsy-serving",model="exaone"} 2
nopsy_placement_spans_cards{namespace="nopsy-serving",model="exaone"} 0
nopsy_placement_moving{namespace="nopsy-serving",model="exaone"} 0
nopsy_placement_failed_group_sizes{namespace="nopsy-serving",model="exaone"} 0
nopsy_placement_kv_cache_usage_percent{namespace="nopsy-serving",model="exaone"} 62.0
nopsy_placement_ttft_p95_ms{namespace="nopsy-serving",model="exaone"} 110.0
nopsy_placement_itl_p95_ms{namespace="nopsy-serving",model="exaone"} 18.5
nopsy_placement_preemptions{namespace="nopsy-serving",model="exaone"} 0
nopsy_placement_verdict{namespace="nopsy-serving",model="exaone",verdict="Pass"} 1
nopsy_placement_verdict{namespace="nopsy-serving",model="exaone",verdict="Warn"} 0
nopsy_placement_allocation_mismatch{namespace="nopsy-serving",model="exaone"} 0
nopsy_placement_defrag_moves_planned{namespace="nopsy-serving",model="exaone"} 0
nopsy_placement_free_devices{node="n1",product="RBLN-CA25"} 4
nopsy_placement_stranded_devices{product="RBLN-CA25"} 1
nopsy_placement_whole_free_cards{product="RBLN-CA25"} 1
"#;

#[tokio::test]
async fn monitoring_computes_rates_quantiles_handles_counter_reset_partial_failure_and_ring_eviction() {
    // 5s 간격, 보관 15s(최대 3개 슬롯)로 설정해 용량·만료 퇴출까지 한 번에 검증
    let env = TestEnv::with_options(T0, None, None, 5, 15, 3);

    // Scrape 1 (기준점 적재)
    env.scraper
        .set_gateway(vec![("gw-1", Ok(GW_REP1_S1)), ("gw-2", Ok(GW_REP2_S1))]);
    env.scraper.set_telemetry(vec![("tel-1", Ok(TELEM_S1))]);
    env.scraper.set_operator(vec![("op-1", Ok(OP_S1))]);
    env.monitoring.tick_at(T0).await;

    // Scrape 2 (+5s): gw-1 delta = 20 req (12 MISS, 4 HIT_L1, 4 5xx), gw-2 delta = 5 req (5 HIT_L2) -> 합계 25 req / 5s = 5.0 rps
    env.scraper
        .set_gateway(vec![("gw-1", Ok(GW_REP1_S2)), ("gw-2", Ok(GW_REP2_S2))]);
    env.monitoring.tick_at(T0 + 5_000).await;

    let (st, gw, _) = env.get("/api/admin/v1/monitoring/gateway?group_by=model").await;
    assert_eq!(st, StatusCode::OK);
    let series = gw["series"].as_array().unwrap();
    assert_eq!(series.len(), 2);
    let s2 = &series[1];
    assert_eq!(s2["partial"], false);
    assert_eq!(s2["window_secs"], 5.0);
    assert!((s2["rps"].as_f64().unwrap() - 5.0).abs() < 1e-6);
    assert!((s2["tokens_per_sec"].as_f64().unwrap() - 100.0).abs() < 1e-6); // (300+200)/5s = 100
    assert_eq!(s2["inflight_streams"], 9); // 4 + 5
    // cache_hit_ratio: (4 HIT_L1 + 5 HIT_L2) / 25 = 9/25 = 0.36
    assert!((s2["cache_hit_ratio"].as_f64().unwrap() - 0.36).abs() < 1e-6);
    assert!((s2["cache_ratios"]["HIT_L1"].as_f64().unwrap() - 0.16).abs() < 1e-6);
    assert!((s2["cache_ratios"]["HIT_L2"].as_f64().unwrap() - 0.20).abs() < 1e-6);
    assert_eq!(s2["quota_rejection_ratios"]["rpm"], 1.0);
    assert!((s2["fallback_ratio"].as_f64().unwrap() - 0.20).abs() < 1e-6);
    // status 5xx ratio: 4 / 25 = 0.16
    assert!((s2["status_ratios"]["5xx"].as_f64().unwrap() - 0.16).abs() < 1e-6);
    // duration bucket deltas: le=0.1 -> +5, le=0.5 -> +15, le=1.0 -> +20 (total 20)
    // p50 (rank 10): 0.1 + (0.5 - 0.1) * ((10 - 5) / (15 - 5)) = 0.3s = 300ms
    let p50 = s2["duration_p50_ms"].as_f64().unwrap();
    assert!((p50 - 300.0).abs() < 1e-3, "p50={p50}");
    // p95 (rank 19): 0.5 + (1.0 - 0.5) * ((19 - 15) / (20 - 15)) = 0.9s = 900ms
    let p95 = s2["duration_p95_ms"].as_f64().unwrap();
    assert!((p95 - 900.0).abs() < 1e-3, "p95={p95}");
    assert!((s2["fallback_rps"].as_f64().unwrap() - 1.0).abs() < 1e-6);
    assert!((s2["groups"]["exaone"]["rps"].as_f64().unwrap() - 4.2).abs() < 1e-6); // 21 / 5s

    // Scrape 3 (+10s): gw-1 카운터 리셋(값 감소) + gw-2 정상(+5 req) → 음수 없이 gw-2만 반영
    let gw_rep1_reset = "nopsy_requests_total{tenant_id=\"ten_a\",task=\"chat\",model=\"exaone\",protocol=\"openai_chat\",status_class=\"2xx\",cache_status=\"MISS\"} 2\nnopsy_inflight_streams{tenant_id=\"ten_a\"} 1\n";
    let gw_rep2_s3 = "nopsy_requests_total{tenant_id=\"ten_a\",task=\"chat\",model=\"exaone\",protocol=\"openai_chat\",status_class=\"2xx\",cache_status=\"HIT_L2\"} 20\nnopsy_inflight_streams{tenant_id=\"ten_b\"} 2\n";
    env.scraper
        .set_gateway(vec![("gw-1", Ok(gw_rep1_reset)), ("gw-2", Ok(gw_rep2_s3))]);
    env.monitoring.tick_at(T0 + 10_000).await;

    // Scrape 4 (+15s): gw-1 응답 실패(Err) + gw-2 정상(+10 req) → partial: true, T0 샘플은 용량(max_points=3)으로 퇴출!
    let gw_rep2_s4 = "nopsy_requests_total{tenant_id=\"ten_a\",task=\"chat\",model=\"exaone\",protocol=\"openai_chat\",status_class=\"2xx\",cache_status=\"HIT_L2\"} 30\nnopsy_inflight_streams{tenant_id=\"ten_b\"} 1\n";
    env.scraper
        .set_gateway(vec![("gw-1", Err("connection refused")), ("gw-2", Ok(gw_rep2_s4))]);
    env.monitoring.tick_at(T0 + 15_000).await;

    let (_, gw_all, _) = env.get("/api/admin/v1/monitoring/gateway").await;
    let all = gw_all["series"].as_array().unwrap();
    assert_eq!(all.len(), 3, "용량 3 슬롯 상한 유지(T0 퇴출)");
    assert_eq!(all[0]["scraped_at_unix_ms"], T0 + 5_000);
    assert_eq!(all[1]["rps"], 1.0, "리셋된 gw-1은 건너뛰고 gw-2(+5/5s=1.0)만 반영");
    assert_eq!(all[2]["partial"], true, "gw-1 스크레이프 실패 표시");
    assert_eq!(all[2]["rps"], 2.0, "gw-2(+10/5s=2.0) 합산");

    // since_unix_ms 증분 조회 확인
    let (_, gw_inc, _) = env
        .get(&format!(
            "/api/admin/v1/monitoring/gateway?since_unix_ms={}",
            T0 + 10_000
        ))
        .await;
    let inc = gw_inc["series"].as_array().unwrap();
    assert_eq!(inc.len(), 1);
    assert_eq!(inc[0]["scraped_at_unix_ms"], T0 + 15_000);

    // NPU & Placement 시계열 확인
    let (st, npu, _) = env.get("/api/admin/v1/monitoring/npu").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(npu["series"][0]["devices"][0]["temperature_c"], 61.0);
    assert_eq!(npu["series"][0]["endpoints"][0]["routing_state"], "HEALTHY");

    let (st, pl, _) = env.get("/api/admin/v1/monitoring/placement").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pl["series"][0]["models"][0]["verdict"], "Pass");
    assert_eq!(pl["series"][0]["products"][0]["whole_free_cards"], 1);
}

#[tokio::test]
async fn circuit_pubsub_buffers_replays_with_last_event_id_and_streams_live() {
    let env = TestEnv::with_options(T0, None, None, 5, 1800, 3);
    let _bg = spawn_background(
        env.monitoring.clone(),
        env.valkey.clone(),
        Arc::new(|| T0 + 1_000),
        Duration::from_secs(60),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;

    // 상한 3개에 4개 발행 → seq 1은 퇴출되고 seq 2, 3, 4만 버퍼에 남는다.
    for i in 1..=4 {
        env.valkey.publish_circuit(CircuitEvent {
            endpoint_id: format!("ep-{i}"),
            reason: "TDR_EVENT".into(),
            at_unix_ms: T0 + i * 100,
        });
    }
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Last-Event-ID: 2 로 재연결 → seq 3, 4 리플레이 후 실시간 발행 seq 5 수신!
    let req = Request::builder()
        .method(Method::GET)
        .uri("/api/admin/v1/events/circuit")
        .header("authorization", format!("Bearer {ADMIN_TOKEN}"))
        .header("last-event-id", "2")
        .body(Body::empty())
        .unwrap();
    let resp = env.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body_stream = resp.into_body().into_data_stream();

    // 실시간 이벤트 1건 추가 발행
    env.valkey.publish_circuit(CircuitEvent {
        endpoint_id: "ep-live".into(),
        reason: "P12".into(),
        at_unix_ms: T0 + 999,
    });

    let mut collected = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !collected.contains("ep-live") && tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(chunk))) = tokio::time::timeout(Duration::from_millis(200), body_stream.next()).await {
            collected.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    assert!(!collected.contains("ep-1"), "퇴출된 seq 1 미포함: {collected}");
    assert!(!collected.contains("ep-2"), "Last-Event-ID=2 이전 미포함: {collected}");
    assert!(collected.contains("id: 3") && collected.contains("ep-3"), "{collected}");
    assert!(collected.contains("id: 4") && collected.contains("ep-4"), "{collected}");
    assert!(
        collected.contains("id: 5") && collected.contains("ep-live"),
        "{collected}"
    );
}

#[tokio::test]
async fn gateway_config_redacts_credentials_and_placement_ops_validate_and_persist() {
    let dir = tempfile::tempdir().unwrap();
    let gw_cfg = dir.path().join("gateway.yaml");
    std::fs::write(
        &gw_cfg,
        "listen: 0.0.0.0:8080\nvalkey_url: redis://default:topsecretpass@valkey.internal:6379/0\nguardrail_ml:\n  tokenizer_path: /models/tokenizer.json\n  max_tokens: 512\n",
    )
    .unwrap();
    let env = TestEnv::with_options(T0, None, Some(gw_cfg), 5, 1800, 500);

    // 1. gateway.yaml 조회: valkey_url 비밀번호 가림, max_tokens/tokenizer_path 보존
    let (st, cfg_res, raw_cfg) = env.get("/api/admin/v1/config/gateway").await;
    assert_eq!(st, StatusCode::OK);
    assert!(!raw_cfg.contains("topsecretpass"), "비밀번호 유출 금지: {raw_cfg}");
    assert_eq!(cfg_res["config"]["valkey_url"], "redis://***@valkey.internal:6379/0");
    assert_eq!(cfg_res["config"]["guardrail_ml"]["max_tokens"], 512);
    assert_eq!(
        cfg_res["config"]["guardrail_ml"]["tokenizer_path"],
        "/models/tokenizer.json"
    );

    // 2. 잘못된 products.yaml / defrag.yaml → 400
    let (st, err, _) = env
        .request(
            Method::PUT,
            "/api/admin/v1/placement/specs",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({"products": [{"product": "RBLN-CA25", "devicesPerCard": 3, "deviceMemoryGib": -1.0, "dtypes": []}]})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "validation_failed");

    let (st, err, _) = env
        .request(
            Method::PUT,
            "/api/admin/v1/placement/defrag",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({"enabled": true, "maxMoves": 0, "minAvailable": -1})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "validation_failed");

    // 3. 정상 사양표·조각모음 저장(서로 덮어쓰지 않고 공존 확인)
    let (st, sp_ok, _) = env
        .request(
            Method::PUT,
            "/api/admin/v1/placement/specs",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({"products": [{
                "product": "RBLN-CA25",
                "devicesPerCard": 4,
                "deviceMemoryGib": 20.0,
                "allowCardSplit": true,
                "dtypes": ["fp16", "int8"]
            }]})),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let rv1 = sp_ok["resource_version"].as_str().unwrap().to_string();

    let (st, df_ok, _) = env
        .request(
            Method::PUT,
            "/api/admin/v1/placement/defrag",
            Some(ADMIN_TOKEN),
            Some(&rv1),
            Some(json!({"enabled": true, "maxMoves": 2, "minAvailable": 1})),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(df_ok["from_configmap"], true);
    assert_eq!(df_ok["defrag"]["enabled"], true);
    assert_eq!(df_ok["defrag"]["maxMoves"], 2);

    let (_, sp_after, _) = env.get("/api/admin/v1/placement/specs").await;
    assert_eq!(sp_after["overrides"].as_array().unwrap().len(), 1);

    // 4. 수동 재배치 요청 어노테이션(revision = 현재 revision + 1)
    env.kube.seed(
        &format!("/apis/nopsy.ai/v1alpha1/namespaces/{NS}/nopsymodels/exaone"),
        json!({
            "apiVersion": "nopsy.ai/v1alpha1",
            "kind": "NopsyModel",
            "metadata": {"name": "exaone", "namespace": NS},
            "spec": {
                "servedModelName": "exaone-3.5-32b",
                "source": {"hfId": "LGAI-EXAONE/EXAONE-3.5-32B-Instruct"},
                "task": "chat",
                "modalities": ["text"],
                "image": "img:1",
                "npu": {"product": "RBLN-CA25", "devicesPerReplica": 4},
                "replicas": 1,
                "engine": {"modelImpl": "transformers", "maxModelLen": 8192, "blockSize": 4096, "maxNumBatchedTokens": 512, "maxNumSeqs": 4},
                "compileCache": {"size": "50Gi"}
            },
            "status": {"phase": "Ready", "placement": {"specKey": "abc", "revision": 4}}
        }),
    );
    let (st, mv_err, _) = env
        .request(
            Method::POST,
            "/api/admin/v1/models/exaone/move",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({"cards": []})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(mv_err["error"]["code"], "validation_failed");

    let (st, mv_ok, _) = env
        .request(
            Method::POST,
            "/api/admin/v1/models/exaone/move",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({"cards": ["n1-card2"]})),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(mv_ok["revision"], 5);
    let cr_after = env
        .kube
        .get_raw(&format!("/apis/nopsy.ai/v1alpha1/namespaces/{NS}/nopsymodels/exaone"))
        .unwrap();
    let ann_str = cr_after["metadata"]["annotations"]["nopsy.ai/placement-move"]
        .as_str()
        .unwrap();
    let ann: serde_json::Value = serde_json::from_str(ann_str).unwrap();
    assert_eq!(ann, json!({"revision": 5, "cards": ["n1-card2"]}));
}

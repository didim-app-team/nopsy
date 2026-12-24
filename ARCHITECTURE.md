# ARCHITECTURE.md

본 문서는 **Nopsy**(Rebellions NPU 기반 Rust LLMOps 플랫폼)의 **불변 계약사항(§1)**과 **컴포넌트 간 인터페이스 형태(§2~§3)**를 정의한다. 컴포넌트 내부 구현 상세와 빌드·테스트 명령은 각 서브디렉터리의 `DESIGN.md`에 기록한다.

---

## 1. 계약사항 (Invariants)

1. **단일 추론 런타임 원칙**: 모든 Rebellions NPU 추론 워크로드는 `vllm-rbln`으로만 서빙한다. `ATOM`(`RBLN-CA22`, `RBLN-CA25`) 노드는 `--model-impl optimum`(`transformers`) 정적 그래프 경로를 사용하고, `Rebel100`(`RBLN-CR13`) 노드는 `--model-impl vllm`(`torch.compile`)을 기본으로 하되 검증된 모델에 한해 `optimum` 경로를 허용한다. `SGLang`·`Ollama` 엔진은 별도로 구동하지 않으며 클라이언트 프로토콜 호환성은 `gateway` 계층에서만 제공한다.
2. **Cold Compile 회피 계약**: 컴파일 캐시 키 계산과 재사용 판정은 `vllm-rbln`(`VLLM_CACHE_ROOT`)에 위임하고 Nopsy는 별도 해시·매니페스트를 두지 않는다. 대신 서빙 Deployment는 선행 Warm-up `Job`이 동일 이미지·동일 서빙 옵션으로 공유 캐시 볼륨(RWX PVC)을 채운 뒤에만 스케일아웃한다(§3.6).
3. **단일 진입점 및 Zero-Trust 경계**: 외부·내부 클라이언트는 `vllm-rbln` Pod를 직접 호출할 수 없으며 반드시 `gateway`를 경유한다. 유효한 `VirtualKey` 인증, 테넌트별 토큰·동시성 쿼터 승인, 입력 가드레일 통과 없이는 업스트림 추론 요청을 전송하지 않는다.
4. **스트리밍 안전성 및 PII 비노출 계약**: 입출력 가드레일은 SSE/NDJSON 청크 경계에 걸친 민감 문자열이 부분 유출되지 않도록 UTF-8 문자 경계를 보존하는 DFA Hold-back 버퍼링을 강제한다. Round-trip PII는 요청 단위 임시 키 기반 `HMAC-SHA256` Vault로 가명화하여 업스트림 모델에 원문이 전달되지 않게 하고 응답 스트림에서만 복원하며, **입출력 가드레일에서 PII 가명화 또는 마스킹(`REDACTED`)이 1건이라도 발생한 요청·응답은 모든 캐시 계층을 강제 우회(`BYPASS`)**한다. 감사 로그(`AuditRecord`)에는 프롬프트·응답 원문 및 API 시크릿을 절대 기록하지 않는다.
5. **테넌트·컨텍스트 격리 및 보수적 캐싱**: L1(`moka`), L2(`Valkey`), L3(`VectorStore`, 구현체 미정)의 모든 캐시 조회·저장은 `(tenant_id, model_alias, system_prompt_hash, tools_schema_hash, guard_policy_version)` 네임스페이스로 엄격히 격리하며, L3 시맨틱 캐시는 싱글턴 질의에만 허용한다. 정상 종료(`finish_reason == "stop"`)되지 않았거나 크기 상한을 초과한 스트림은 캐시에 저장하지 않는다.
6. **엔드포인트 단위 하드웨어 서킷브레이킹**: `telemetry`는 Kubelet 디바이스 할당 정보와 `RSMD` 상태를 결합해 **서빙 엔드포인트(Pod) 단위**로 상태를 판정한다. 할당된 카드 중 하나라도 `P6`/`P10`(Thermal Throttling)이거나 하트비트가 지연(`> 15s`)되면 가중치를 감쇠(`DEGRADED`)하고, `P12`(System Abort/Hang)·`rbln_npu_health == 1`·`status == fault|not_found`·`TDR_EVENT`/`CP_EVENT`/`RSD_HARD_RESET` 발생 또는 하트비트 만료(`> 30s`) 시 가중치를 `0`으로 차단(`CIRCUIT_OPEN`)하며, 모든 할당 카드가 정상 상태(`P2`/`P4`/`P14` 및 `ready|busy`, `rbln_npu_health == 0`)로 연속 복구된 뒤에만 트래픽을 재개한다.
7. **2단계 라우팅 계약**: 라우팅은 **모델 선택(`ModelRouter`) → 엔드포인트 선택(`EndpointRouter`)** 순서로만 수행한다. `ModelRouter`는 요청 본문을 수정하지 않고 설정된 규칙과 폴백 체인으로 실제 모델을 결정한다. 모델 간 폴백은 클라이언트에 첫 바이트를 보내기 전에만 허용하며 스트리밍 도중에는 전환하지 않는다. 폴백 대상(1순위가 아닌 모델)이 생성한 응답은 캐시에 저장하지 않는다.
8. **비동기 런타임 논블로킹 규칙**: `gateway`의 `tokio` I/O 워커 스레드에서는 CPU 집약 작업(ONNX 추론, 토크나이징, 대용량 해싱)이나 블로킹 호출을 직접 수행하지 않으며 유한 크기(bounded) 전용 실행 풀로 격리한다. 실행 풀 포화 또는 타임아웃 시 스테이지별 명시적 정책(보안 필터 기본값 `fail_closed`)을 따른다.

---

## 2. 시스템 토폴로지 및 컴포넌트 경계

Nopsy는 Kubernetes(RBLN Cloud Native Stack, `RCNS` + Dynamic Resource Allocation/`rebellions.ai/npu`) 클러스터 위에서 아래 크레이트 및 배포 컴포넌트로 구성된다.

| 컴포넌트 | 경로 (예정) | 언어 / 런타임 | 책임 경계 |
|----------|-------------|---------------|-----------|
| `common` | `crates/nopsy-common/` | Rust 라이브러리 | 컴포넌트 간 공유 도메인 스키마(`CanonicalChatRequest`, `NpuEndpointHealthSnapshot`, `AuditRecord`), 해시 규약, 핵심 플러그인 trait 정의 |
| `proto` | `crates/nopsy-proto/` | Rust (`tonic`, `prost`) | 벤더링된 `rbln_services.proto` 스키마 및 gRPC 생성 코드 버전 관리 |
| `gateway` | `crates/nopsy-gateway/` | Rust (`axum`, `hyper`, `tokio`) | OpenAI·Ollama 호환 HTTP/SSE 인그레스, `VirtualKey` 인증·쿼터·일 단위 사용량 집계·Prometheus 메트릭, 2단계 스트리밍 가드레일, 3계층 캐시(L1/L2/L3), 규칙 기반 모델 라우팅·폴백, Prefix-Affinity & 헬스 인식 엔드포인트 라우팅 |
| `telemetry` | `crates/nopsy-telemetry/` | Rust (`tonic`, OTel) | 노드별 `RSMD` gRPC 및 Kubelet `PodResourcesLister` 수집, Pod별 NPU 상태 스냅샷을 `Valkey`로 발행, Prometheus/OTLP 메트릭 익스포트 |
| `deploy` | `deploy/k8s/base/` | Kustomize (K8s) | `gateway`·`telemetry`·`Valkey` 매니페스트와 `vllm-rbln` 서빙 예시(`ATOM`: `optimum`, `Rebel100`: `vllm`), 컴파일 캐시 RWX PVC 및 Warm-up `Job`, NPU 리소스 요청. 하부 클러스터·드라이버·NPU Operator는 Rebellions `RCNS`가 제공하며 Nopsy 범위 밖이다. |

---

## 3. 컴포넌트 간 인터페이스 형태

### 3.1 Client ↔ `gateway` HTTP/SSE 인터페이스

`gateway`는 공개 인그레스 포트에서 OpenAI 호환 및 Ollama 호환 엔드포인트를 노출하고 내부 정규화 타입으로 변환해 처리한다(`POST /v1/responses`는 MVP 범위에서 제외한다).

- **OpenAI 호환 경로**:
  - `POST /v1/chat/completions` (단건 JSON 및 `stream: true` SSE; 업스트림 스트리밍 호출 시 토큰 정산을 위해 `stream_options: {"include_usage": true}`를 강제 주입)
  - `POST /v1/embeddings`
  - `GET /v1/models`
- **Ollama 호환 경로** (`vllm-rbln` 백엔드로 프록시 변환):
  - `POST /api/chat` (`stream` 기본값 `true` NDJSON ↔ 내부 SSE 청크 양방향 변환)
  - `POST /api/generate`
  - `POST /api/embed`
  - `GET /api/tags` (등록된 `model_alias` 카탈로그 반환)
- **응답 헤더 및 스트리밍 가드레일 종료 규약**:
  - `x-nopsy-request-id`: UUIDv7 요청 식별자
  - `x-nopsy-cache-status`: `HIT_L1` | `HIT_L2` | `HIT_L3` | `MISS` | `BYPASS`
  - `x-nopsy-guardrail-action`: `ALLOW` | `REDACTED` | `BLOCKED`
    - 비스트리밍 응답: 입력·출력 가드레일 통합 최종 판정 기록.
    - 스트리밍(`stream: true`) 응답: HTTP 헤더 플러시 시점의 **입력 가드레일 판정**만 기록한다.
  - `x-nopsy-backend-pool`: 라우팅된 NPU 풀 식별자 (예: `atom-ca25-pool`, `rebel100-cr13-pool`)
  - `x-nopsy-resolved-model`: `ModelRouter`가 최종 선택한 실제 모델 (§3.7)
  - **스트리밍 중 출력 가드레일 차단(`BLOCKED`) 시 프로토콜 규약**: 업스트림 읽기를 즉시 중단하고, OpenAI SSE는 `event: error\ndata: {"error":{"type":"guardrail_blocked","code":"output_policy_violation","request_id":"<id>"}}\n\n` 전송 후 `[DONE]` 없이 스트림을 닫으며, Ollama NDJSON은 `{"error":"output blocked by guardrail","done":true}\n` 전송 후 종료한다.

### 3.2 `VirtualKey` 저장소 및 분산 쿼터 스키마

- **키 공급 및 핫 리로드**: 기본 `KeyStore`는 선언형 설정 파일(`keys.yaml`, K8s `Secret` 볼륨 마운트)을 로드하며 파일시스템 워처(`notify`) 및 `SIGHUP` 시그널을 통해 `ArcSwap` 인메모리 테이블을 무중단 핫 리로드한다.
- **인증 방식**: 공개 리스너는 `Authorization: Bearer nopsy_vk_<id>_<secret>` 헤더를 필수로 요구한다. 무인증 로컬 Ollama 클라이언트 지원이 필요한 경우에만 별도 바인드 포트(`internal_ollama_listener`, ClusterIP/localhost 전용)를 열어 지정된 기본 `key_id`로 매핑한다.

```json
{
  "key_id": "vk_01j...",
  "tenant_id": "ten_core",
  "secret_sha256": "<hex>",
  "allowed_models": ["llama-3.3-70b", "exaone-3.5-32b"],
  "rpm_limit": 600,
  "tpm_limit": 200000,
  "max_concurrent_streams": 32,
  "daily_token_budget": 5000000,
  "guard_policy_id": "default-kr-strict",
  "semantic_cache_enabled": true
}
```

- **Valkey 원자적 Lua 쿼터 및 리스(Lease) 키 레이아웃**:
  - `nopsy:quota:{tenant_id}:{key_id}:rpm:{epoch_minute}`: 원자적 Lua 스크립트로 한도 확인 후 증가(`TTL 120s`).
  - `nopsy:quota:{tenant_id}:{key_id}:tpm:{epoch_minute}`: `TokenEstimator`로 입력 토큰을 선차감하고, 응답/스트림 종료 시 업스트림 `usage` 기준 실제 출력 토큰을 정산(`TTL 120s`).
  - `nopsy:quota:{tenant_id}:{key_id}:inflight` (`ZSET`, score = `expires_at_unix_ms`, member = `request_id`): 요청 진입 시 Lua 스크립트로 만료된 리스(`ZREMRANGEBYSCORE <= now`)를 먼저 수거한 뒤 `ZCARD < max_concurrent_streams`일 때만 리스(`lease_ttl_sec = 120`)를 발급하고, 스트림 종료 시 `ZREM`으로 즉시 반납하여 게이트웨이 비정상 종료 시 세마포어 영구 누수를 방지한다.
- **일 단위 사용량 집계 및 예산 (`daily_token_budget`)**:
  - `nopsy:usage:{tenant_id}:{key_id}:{yyyymmdd}` (`Hash`, UTC 기준 일자, `TTL 35d`): 필드 `{model}:requests`, `{model}:prompt_tokens`, `{model}:completion_tokens`, `{model}:cache_hits`. `model`은 `ModelRouter`가 선택한 실제 모델(`resolved_model`)이다.
  - 갱신은 TPM 정산과 **동일한 Lua 스크립트**에서 `HINCRBY`로 수행해 추가 왕복을 만들지 않는다. 캐시 적중(`HIT_*`) 응답은 `requests`·`cache_hits`만 증가시키고 토큰은 집계·예산에서 제외한다(NPU 미사용).
  - `daily_token_budget`(생략 또는 `0` = 무제한)은 키 단위 당일 `prompt_tokens + completion_tokens` 합계가 한도 이상이면 승인 단계에서 `429`(`code: "daily_budget_exceeded"`)로 거절한다. 이미 진행 중인 요청은 중단하지 않으므로 한도는 최대 동시 요청분만큼 초과될 수 있다(소프트 상한).
  - 집계 조회 API·UI는 본 계약 범위 밖이며 별도 관리 UI 계획으로 분리한다([ROADMAP.md](ROADMAP.md) §3). 장기 보관·정밀 분석은 `AuditRecord` 외부 수집(OTLP Log)에 위임한다.

### 3.3 3계층 캐시 키 및 벡터 페이로드 스키마

- **캐시 강제 우회(`BYPASS`) 조건**:
  1. 입력 가드레일이 `BLOCKED` 또는 `REDACTED`(Round-trip PII/시크릿 감지 1건 이상)로 판정한 요청.
  2. `Cache-Control: no-cache` 헤더 포함 또는 `temperature > cache_max_temperature` 비결정적 샘플링 요청.
  3. **L3 시맨틱 캐시 한정 추가 우회**: 멀티턴 대화(`user` 역할 메시지 2개 이상 또는 `tool` 역할 메시지 포함) 및 `tool_choice != "none"` 요청은 문맥 오적중 방지를 위해 L1·L2 Exact 캐시만 조회하고 L3는 `BYPASS`한다.
- **적재(Write) 허용 조건**: 출력 가드레일 개입이 `ALLOW`이고, `finish_reason == "stop"`으로 정상 완결되었으며, 직렬화 응답 크기가 `max_cacheable_response_bytes`(기본 `262144` 바이트) 이하인 응답만 캐시에 저장한다.
- **네임스페이스 해시 (`namespace_hash`)**:
  - `SHA256(tenant_id || "\0" || model_alias || "\0" || system_prompt_hash || "\0" || tools_schema_hash || "\0" || guard_policy_version)`
- **L1 (`moka`) & L2 (`Valkey`) Exact 키**:
  - `nopsy:cache:v1:{namespace_hash}:{SHA256(normalized_messages || canonical_sampling_params)}`
  - `canonical_sampling_params` 필수 포함 필드: `temperature`, `top_p`, `max_tokens`(`max_completion_tokens`), `stop`, `response_format`, `tool_choice`, `seed`.
- **L3 (`VectorStore` trait) Semantic Entry 및 만료 처리**: 구현체(Valkey Search / pgvector / 프로세스 내 HNSW / Qdrant)는 M4 착수 전 벤치마크로 확정한다([ROADMAP.md](ROADMAP.md) §3). 어떤 구현체든 아래 계약을 만족해야 한다.
  - 조회 시 필수 필터: `namespace_hash == <hash>` AND `expires_at_unix_ms > <now>` 조건 하에 `cosine_similarity >= similarity_threshold` (기본 `0.94`).
  - `response_valkey_ref` 본문 조회 시 Valkey TTL 만료로 키가 없으면 Miss로 처리하고 비동기 백그라운드 태스크로 해당 벡터 엔트리를 삭제(Lazy Eviction)한다. 구현체가 키 단위 TTL을 네이티브로 지원하면 이 정리 경로는 생략할 수 있다.

```json
{
  "namespace_hash": "<sha256-hex>",
  "model_alias": "exaone-3.5-32b",
  "created_at_unix_ms": 1798112000000,
  "expires_at_unix_ms": 1798115600000,
  "response_valkey_ref": "nopsy:cache:blob:<sha256-hex>",
  "usage": { "prompt_tokens": 412, "completion_tokens": 198 }
}
```

### 3.4 가드레일 판정 및 감사 이벤트(`AuditRecord`) 스키마

- **Round-trip PII 토큰 포맷**: `[[PII:{ENTITY_TYPE}:{HMAC_HEX_12}]]` (예: `[[PII:KR_RRN:9f3a1c8b02e1]]`). 요청별 임시 비밀키와 `Vault` 매핑은 메모리에서만 유지되며 스트림 종료 즉시 `zeroize`로 소거한다.
- **UTF-8 보존 스트리밍 Hold-back 규칙**: SSE/NDJSON 파서가 추출한 텍스트 델타를 DFA 스캐너에 투입하되, 부분 일치(`live`) 접미 구간은 보류 버퍼에 유지하고 불일치 확정(`dead`) 구간만 **유효한 UTF-8 문자 경계(`floor_char_boundary`)** 단위로 잘라 클라이언트에 플러시한다.
- **ONNX 추론 예산**: ML 분류기(`ml-onnx` feature)는 INT8 양자화 모델을 기본으로 사용하며, 전용 스레드풀 대기 포함 최대 타임아웃(기본 `50ms`) 초과 시 스테이지 정책(`fail_closed` 기본)에 따라 처리한다.
- **감사 이벤트 (`AuditRecord`, NDJSON / OTLP Log)**:

```json
{
  "timestamp": "2026-12-24T11:33:00Z",
  "request_id": "0193f8...",
  "tenant_id": "ten_core",
  "key_id": "vk_01j...",
  "protocol": "openai_chat",
  "model_alias": "exaone-3.5-32b",
  "cache_status": "BYPASS",
  "guardrail": {
    "input_action": "REDACTED",
    "output_action": "ALLOW",
    "triggered_scanners": ["pii_kr_rrn", "pii_phone"],
    "ml_injection_score": 0.04,
    "scan_latency_us": 1840
  },
  "routing": {
    "requested_model": "auto-chat",
    "resolved_model": "exaone-3.5-32b",
    "route_rule": "long-context",
    "fallback_attempts": 0,
    "endpoint_id": "ep-vllm-atom-0",
    "npu_family": "RBLN-CA25",
    "routing_mode": "prefix_affinity",
    "prefix_hash": "a81c04f29910ab31"
  },
  "metrics": {
    "ttft_ms": 48,
    "total_latency_ms": 912,
    "prompt_tokens": 512,
    "completion_tokens": 128
  }
}
```

### 3.5 `telemetry` ↔ `gateway` NPU 엔드포인트 상태 전송 및 라우팅 계약

- **디바이스 ↔ Pod 매핑**: `telemetry` DaemonSet은 호스트의 Kubelet `PodResourcesLister` gRPC 소켓(`/var/lib/kubelet/pod-resources/kubelet.sock`, Device Plugin `rebellions.ai/npu` 및 DRA `DynamicResources` 지원; 비-K8s 환경은 정적 매핑 설정 폴백)을 조회해 각 서빙 Pod(`backend_endpoint`)에 할당된 NPU 디바이스 UUID 목록을 식별하고, 노드의 `RSMD`(`rbln_services.proto`) 메트릭·이벤트 및 해당 Pod의 `vllm` `/metrics`를 결합해 **Pod 단위 `NpuEndpointHealthSnapshot`**을 생성한다.
- **전송 토폴로지 (`Valkey` 중계)**:
  1. **주기적 스냅샷 (`5s` 간격)**: `Valkey` 키 `nopsy:health:endpoint:{endpoint_id}`에 JSON 직렬화 저장(`TTL 30s`). 다중 `gateway` 레플리카는 `2s` 주기로 로컬 스냅샷 테이블을 동기화한다.
  2. **긴급 장애 브로드캐스트**: `CIRCUIT_OPEN` 전이 이벤트(`TDR_EVENT`, `P12` 등) 발생 즉시 `Valkey` Pub/Sub 채널 `nopsy:events:circuit`으로 발행하여 모든 `gateway` 레플리카가 밀리초 단위로 해당 엔드포인트를 배제한다.

```json
{
  "endpoint_id": "ep-vllm-atom-0",
  "node_name": "npu-worker-01",
  "pod_name": "vllm-atom-0",
  "backend_endpoint": "http://10.42.3.15:8000",
  "npu_product": "RBLN-CA25",
  "model_impl": "optimum",
  "allocated_devices": [
    {
      "name": "rbln0",
      "uuid": "00000000-...",
      "status": "busy",
      "rbln_npu_health": 0,
      "p_state": "P2",
      "temperature_c": 61.5,
      "power_watt": 142.0,
      "memory_used_bytes": 25769803776,
      "memory_total_bytes": 68719476736,
      "utilization_pct": 82.0,
      "last_fault_event": null
    }
  ],
  "vllm_queue_waiting": 3,
  "vllm_kv_cache_usage_pct": 54.2,
  "routing_state": "HEALTHY",
  "weight_multiplier": 1.0,
  "updated_at_unix_ms": 1798112001000
}
```

- **상태 전이 및 Staleness 계약 (`routing_state`)**:
  - `HEALTHY` (`weight_multiplier = 1.0`): 할당된 모든 디바이스가 `P2`/`P4`/`P14`(Idle), `status`가 `ready` 또는 `busy`, `rbln_npu_health == 0`이며 스냅샷 경과 시간이 `<= 15s`.
  - `DEGRADED` (`weight_multiplier = 0.25`): 할당된 디바이스 중 하나 이상이 `P6`/`P10`(Thermal Throttling)이거나, `vllm_queue_waiting`이 소프트 임계치를 초과하거나, 스냅샷 경과 시간이 `15s < age <= 30s`(Heartbeat 지연).
  - `CIRCUIT_OPEN` (`weight_multiplier = 0.0`): 할당된 디바이스 중 하나라도 `P12`(System Abort/Hang), `status == fault|not_found`, `rbln_npu_health == 1`, `TDR_EVENT`·`CP_EVENT`·`RSD_HARD_RESET` 수신, 또는 스냅샷 경과 시간 `> 30s`/Valkey 키 만료 시 즉시 전환. 이후 연속 6회(`30s`) 정상 스냅샷(`P2`/`P4`/`P14` & `ready|busy` & `rbln_npu_health == 0`) 확인 시 `DEGRADED`를 거쳐 `HEALTHY`로 복귀.
- **Prefix-Affinity 및 핫스팟 방지 라우팅 규칙**:
  - `system_prompt`와 `tools` 정규화 바이트 합이 최소 길이(`64` 바이트) 이상이면 `prefix_hash = fnv1a_64(system_prompt || tools_canonical_json)` 기반 Bounded-Load Consistent Hashing으로 라우팅한다.
  - 둘 다 비어 있거나 `64` 바이트 미만인 경우 동일 해시 쏠림(Hotspot)을 막기 위해 `HEALTHY` 풀 내 **Least-Loaded (`vllm_queue_waiting + local_inflight` 최소)** 엔드포인트로 라우팅한다.

### 3.6 컴파일 캐시 운영 계약 (`vllm-rbln` 네이티브 캐시)

- **캐시 키·재사용 판정은 `vllm-rbln`이 소유한다.** 키에는 `max_model_len`, `block_size`, `max_num_seqs`, `max_num_batched_tokens`, `kv_cache_dtype`, PP/DP 정도, 가중치 식별자(HF 커밋), `rebel-compiler` major.minor 버전, NPU 타입 등이 포함된다(`vllm-rbln 0.12.1` 기준, 버전마다 규칙이 바뀔 수 있으므로 Nopsy는 이 계산식을 복제하지 않는다). 저장 위치는 `VLLM_CACHE_ROOT`(`vllm` 구현: `rbln/*.bin`, `optimum` 구현: `compiled_models/<name>/*.rbln`)이다.
- **공유 볼륨**: 같은 역할의 모든 서빙 Pod는 하나의 `ReadWriteMany` PVC를 `VLLM_CACHE_ROOT`로 마운트한다. PVC는 Helm/Kustomize 삭제 시에도 보존(`resource-policy: keep` 상당)한다.
- **Warm-up `Job` → 서빙 `Deployment` 순서**: 최초 배포 또는 모델·서빙 옵션·SDK 버전 변경 시, 서빙과 **동일한 이미지·동일한 서빙 옵션**으로 replica 1의 Warm-up `Job`(서버 기동 후 warm-up 완료 시 종료; 캐시는 warm-up 성공 후에만 저장됨)을 먼저 실행하고, 완료 후 Deployment를 목표 replica로 확장한다.
- **무효화 규칙**: `rebel-compiler` major.minor 또는 캐시 키 옵션이 바뀌면 재컴파일이 발생하므로 Warm-up `Job`을 다시 실행한다. 캐시 용량 초과(`Disk quota exceeded`)에 대비해 PVC 크기를 모델 크기·PP 정도에 맞춰 사전 산정한다.

### 3.7 `ModelRouter` 가상 모델·규칙·폴백 계약

- **설정 공급**: `models.yaml`(K8s `ConfigMap`)을 `keys.yaml`과 같은 방식(`notify` + `ArcSwap`)으로 무중단 핫 리로드한다. `GET /v1/models`·`GET /api/tags`는 실제 모델과 가상 모델을 함께 노출한다.
- **해석 순서**:
  1. 요청 `model`이 실제 모델이면 그대로 사용하고, 가상 모델이면 `rules`를 위에서부터 평가해 **처음 일치한 규칙**의 `targets`를 쓴다. 일치하는 규칙이 없으면 `default_targets`를 쓴다.
  2. `targets` 중 `max_model_len < 추정 입력 토큰 + max_tokens`인 모델은 제외한다.
  3. 남은 `targets`를 `tier`(기본 `0`) 오름차순으로 시도한다. 같은 `tier`에 여러 모델이 있으면 `weight`(기본 `1`) 비율로 하나를 고르고, 실패하면 다음 `tier`로 넘어간다.
- **규칙 조건 (모두 AND, 생략 시 무조건 일치)**: `min_input_tokens`, `max_input_tokens`(`TokenEstimator` 기준), `has_tools`, `tenant_ids`, `route_hint`(요청 헤더 `x-nopsy-route-hint` 값과 일치).
- **폴백 트리거**: 대상 모델의 모든 엔드포인트가 `CIRCUIT_OPEN`, 업스트림 연결 실패·타임아웃, 응답 헤더 전 `429`/`5xx`. `4xx`(`429` 제외)는 폴백하지 않고 그대로 반환한다. 시도 횟수는 `max_fallback_attempts`(기본 `2`)로 제한한다.
- **쿼터·캐시와의 관계**:
  - `VirtualKey.allowed_models`는 클라이언트가 요청한 이름(가상 모델 포함)으로 검사한다. 가상 모델을 허용받으면 그 대상 모델 사용도 허용된다.
  - TPM 정산은 실제 사용량(`usage`) 기준이다.
  - 캐시 네임스페이스의 `model_alias`는 요청한 이름을 쓰고, 1순위 대상이 생성한 응답만 저장한다(§1.7).

```yaml
virtual_models:
  - name: auto-chat
    max_fallback_attempts: 2
    rules:
      - name: long-context
        when: { min_input_tokens: 8000 }
        targets:
          - { model: exaone-3.5-32b, tier: 0 }
          - { model: llama-3.3-70b, tier: 1 }
      - name: tool-use
        when: { has_tools: true }
        targets:
          - { model: llama-3.3-70b, tier: 0 }
    default_targets:
      - { model: exaone-3.5-2.4b, tier: 0, weight: 90 }
      - { model: exaone-3.5-32b, tier: 0, weight: 10 }
      - { model: exaone-3.5-32b, tier: 1 }
```

"1순위 대상"은 `tier: 0`에서 선택된 모델을 뜻한다. 위 예시의 `default_targets`는 90:10 가중치 분할(A/B 포함) 뒤 `tier: 1` 폴백으로 동작한다.

### 3.8 `gateway` Prometheus 메트릭 계약

- **노출 경로**: 인증 없는 `metrics_listener`(별도 바인드 포트, ClusterIP/localhost 전용)의 `GET /metrics`. 공개 리스너에는 `/metrics`를 두지 않는다(§1.3).
- **라벨 카디널리티 규칙**: 허용 라벨은 `tenant_id`, `model`(`resolved_model`), `protocol`, `cache_status`, `stage`, `action`, `reason`, `status_class`로 한정한다. `key_id`·`request_id`·프롬프트 파생 값은 라벨로 쓰지 않는다(키 단위 사용량은 §3.2 `nopsy:usage:*` 및 `AuditRecord`).

| 메트릭 | 타입 | 라벨 |
|--------|------|------|
| `nopsy_requests_total` | counter | `tenant_id`, `model`, `protocol`, `status_class`, `cache_status` |
| `nopsy_tokens_total` | counter | `tenant_id`, `model`, `type`(`prompt`\|`completion`) |
| `nopsy_request_duration_seconds` | histogram | `model`, `protocol` |
| `nopsy_ttft_seconds` | histogram | `model` |
| `nopsy_guardrail_actions_total` | counter | `stage`(`input`\|`output`), `action`(`ALLOW`\|`REDACTED`\|`BLOCKED`) |
| `nopsy_quota_rejections_total` | counter | `tenant_id`, `reason`(`rpm`\|`tpm`\|`inflight`\|`daily_budget`) |
| `nopsy_model_fallbacks_total` | counter | `from_model`, `to_model` |
| `nopsy_inflight_streams` | gauge | `tenant_id` |

NPU·`vllm` 메트릭은 `telemetry`(§3.5)가 별도로 노출하며 `gateway`는 이를 중복 수집하지 않는다.

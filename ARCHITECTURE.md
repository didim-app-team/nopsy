# ARCHITECTURE.md

본 문서는 **Nopsy**(Rebellions NPU 기반 Rust LLMOps 플랫폼)의 **불변 계약사항(§1)**과 **컴포넌트 간 인터페이스 형태(§2~§3)**를 정의한다. 컴포넌트 내부 구현 상세와 빌드·테스트 명령은 각 서브디렉터리의 `DESIGN.md`에 기록한다.

---

## 1. 계약사항 (Invariants)

1. **단일 추론 런타임 원칙**: 모든 Rebellions NPU 추론 워크로드는 `vllm-rbln`으로만 서빙한다. `ATOM`(`RBLN-CA22`, `RBLN-CA25`) 노드는 `--model-impl optimum`(`transformers`) 정적 그래프 경로를 사용하고, `Rebel100`(`RBLN-CR13`) 노드는 `--model-impl vllm`(`torch.compile`)을 기본으로 하되 검증된 모델에 한해 `optimum` 경로를 허용한다. `SGLang`·`Ollama` 엔진은 별도로 구동하지 않으며 클라이언트 프로토콜 호환성은 `gateway` 계층에서만 제공한다.
2. **Cold Compile 금지 계약**: 프로덕션 서빙 Pod 기동 시점에는 그래프 컴파일을 수행하지 않는다. 모든 `vllm-rbln` 워크로드는 `CompileManifest` 해시가 일치하는 사전 컴파일 아티팩트(`.rbln` 또는 `.bin`)가 공유 볼륨에서 검증된 경우에만 기동한다.
3. **단일 진입점 및 Zero-Trust 경계**: 외부·내부 클라이언트는 `vllm-rbln` Pod를 직접 호출할 수 없으며 반드시 `gateway`를 경유한다. 유효한 `VirtualKey` 인증, 테넌트별 토큰·동시성 쿼터 승인, 입력 가드레일 통과 없이는 업스트림 추론 요청을 전송하지 않는다.
4. **스트리밍 안전성 및 PII 비노출 계약**: 입출력 가드레일은 SSE/NDJSON 청크 경계에 걸친 민감 문자열이 부분 유출되지 않도록 UTF-8 문자 경계를 보존하는 DFA Hold-back 버퍼링을 강제한다. Round-trip PII는 요청 단위 임시 키 기반 `HMAC-SHA256` Vault로 가명화하여 업스트림 모델에 원문이 전달되지 않게 하고 응답 스트림에서만 복원하며, **입출력 가드레일에서 PII 가명화 또는 마스킹(`REDACTED`)이 1건이라도 발생한 요청·응답은 모든 캐시 계층을 강제 우회(`BYPASS`)**한다. 감사 로그(`AuditRecord`)에는 프롬프트·응답 원문 및 API 시크릿을 절대 기록하지 않는다.
5. **테넌트·컨텍스트 격리 및 보수적 캐싱**: L1(`moka`), L2(`Valkey`), L3(`Qdrant`)의 모든 캐시 조회·저장은 `(tenant_id, model_alias, system_prompt_hash, tools_schema_hash, guard_policy_version)` 네임스페이스로 엄격히 격리하며, L3 시맨틱 캐시는 싱글턴 질의에만 허용한다. 정상 종료(`finish_reason == "stop"`)되지 않았거나 크기 상한을 초과한 스트림은 캐시에 저장하지 않는다.
6. **엔드포인트 단위 하드웨어 서킷브레이킹**: `telemetry`는 Kubelet 디바이스 할당 정보와 `RSMD` 상태를 결합해 **서빙 엔드포인트(Pod) 단위**로 상태를 판정한다. 할당된 카드 중 하나라도 `P6`/`P10`(Thermal Throttling)이거나 하트비트가 지연(`> 15s`)되면 가중치를 감쇠(`DEGRADED`)하고, `P12`(System Abort/Hang)·`rbln_npu_health == 1`·`status == fault|not_found`·`TDR_EVENT`/`CP_EVENT`/`RSD_HARD_RESET` 발생 또는 하트비트 만료(`> 30s`) 시 가중치를 `0`으로 차단(`CIRCUIT_OPEN`)하며, 모든 할당 카드가 정상 상태(`P2`/`P4`/`P14` 및 `ready|busy`, `rbln_npu_health == 0`)로 연속 복구된 뒤에만 트래픽을 재개한다.
7. **비동기 런타임 논블로킹 규칙**: `gateway`의 `tokio` I/O 워커 스레드에서는 CPU 집약 작업(ONNX 추론, 토크나이징, 대용량 해싱)이나 블로킹 호출을 직접 수행하지 않으며 유한 크기(bounded) 전용 실행 풀로 격리한다. 실행 풀 포화 또는 타임아웃 시 스테이지별 명시적 정책(보안 필터 기본값 `fail_closed`)을 따른다.

---

## 2. 시스템 토폴로지 및 컴포넌트 경계

Nopsy는 Kubernetes(RBLN Cloud Native Stack, `RCNS` + Dynamic Resource Allocation/`rebellions.ai/npu`) 클러스터 위에서 아래 크레이트 및 배포 컴포넌트로 구성된다.

| 컴포넌트 | 경로 (예정) | 언어 / 런타임 | 책임 경계 |
|----------|-------------|---------------|-----------|
| `common` | `crates/nopsy-common/` | Rust 라이브러리 | 컴포넌트 간 공유 도메인 스키마(`CanonicalChatRequest`, `NpuEndpointHealthSnapshot`, `CompileManifest`, `AuditRecord`), 해시 규약, 핵심 플러그인 trait 정의 |
| `proto` | `crates/nopsy-proto/` | Rust (`tonic`, `prost`) | 벤더링된 `rbln_services.proto` 스키마 및 gRPC 생성 코드 버전 관리 |
| `gateway` | `crates/nopsy-gateway/` | Rust (`axum`, `hyper`, `tokio`) | OpenAI·Ollama 호환 HTTP/SSE 인그레스, `VirtualKey` 인증·쿼터, 2단계 스트리밍 가드레일, 3계층 캐시(L1/L2/L3), Prefix-Affinity & 헬스 인식 라우팅 |
| `telemetry` | `crates/nopsy-telemetry/` | Rust (`tonic`, OTel) | 노드별 `RSMD` gRPC 및 Kubelet `PodResourcesLister` 수집, Pod별 NPU 상태 스냅샷을 `Valkey`로 발행, Prometheus/OTLP 메트릭 익스포트 |
| `compiler-ctl` | `crates/nopsy-compiler-ctl/` | Rust CLI / K8s Job 래퍼 | `CompileManifest` 해시 계산, 오프라인 사전 컴파일 Job 래핑, 공유 볼륨 아티팩트 고속·전체 무결성 검증(InitContainer 모드 지원) |
| `serving` | `deploy/k8s/base/` | Python (`vllm-rbln`), K8s | `ATOM`(`optimum`) 및 `Rebel100`(`vllm`) 모델 서버 Kustomize 매니페스트, Compile Cache PVC 마운트, NPU 리소스 바인딩 |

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
  "guard_policy_id": "default-kr-strict",
  "semantic_cache_enabled": true
}
```

- **Valkey 원자적 Lua 쿼터 및 리스(Lease) 키 레이아웃**:
  - `nopsy:quota:{tenant_id}:{key_id}:rpm:{epoch_minute}`: 원자적 Lua 스크립트로 한도 확인 후 증가(`TTL 120s`).
  - `nopsy:quota:{tenant_id}:{key_id}:tpm:{epoch_minute}`: `TokenEstimator`로 입력 토큰을 선차감하고, 응답/스트림 종료 시 업스트림 `usage` 기준 실제 출력 토큰을 정산(`TTL 120s`).
  - `nopsy:quota:{tenant_id}:{key_id}:inflight` (`ZSET`, score = `expires_at_unix_ms`, member = `request_id`): 요청 진입 시 Lua 스크립트로 만료된 리스(`ZREMRANGEBYSCORE <= now`)를 먼저 수거한 뒤 `ZCARD < max_concurrent_streams`일 때만 리스(`lease_ttl_sec = 120`)를 발급하고, 스트림 종료 시 `ZREM`으로 즉시 반납하여 게이트웨이 비정상 종료 시 세마포어 영구 누수를 방지한다.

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
- **L3 (`Qdrant`) Semantic Point Payload 및 만료 처리**:
  - 조회 시 필수 필터: `namespace_hash == <hash>` AND `expires_at_unix_ms > <now>` 조건 하에 `cosine_similarity >= similarity_threshold` (기본 `0.94`).
  - `response_valkey_ref` 본문 조회 시 Valkey TTL 만료로 키가 없으면 Miss로 처리하고 비동기 백그라운드 태스크로 해당 Qdrant 포인트를 삭제(Lazy Eviction)한다.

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

### 3.6 `compiler-ctl` ↔ `serving` 컴파일 아티팩트 계약 (`CompileManifest`)

`compiler-ctl`은 아래 필드를 정규화 직렬화한 `compile_hash`(`SHA-256`)를 산출하고 공유 볼륨 `/var/lib/nopsy/compile-cache/{compile_hash}/` 하위에 아티팩트와 `manifest.json`을 기록한다.

```json
{
  "compile_hash": "<sha256-hex>",
  "model_id": "LGAI-EXAONE/EXAONE-3.5-32B-Instruct",
  "model_revision": "main@e4b1...",
  "npu_product": "RBLN-CR13",
  "model_impl": "vllm",
  "sdk_version": "2026.12.18.0",
  "rebel_compiler_version": "0.12.1",
  "vllm_rbln_version": "0.12.1",
  "vllm_version": "0.12.0",
  "torch_version": "2.6.0",
  "compile_params": {
    "dtype": "bfloat16",
    "quantization": "w4a16",
    "kv_cache_dtype": "auto",
    "enable_prefix_caching": true,
    "max_model_len": 32768,
    "block_size": 16,
    "max_num_seqs": 32,
    "max_num_batched_tokens": 4096,
    "tensor_parallel_size": 4,
    "rsd_num_devices": null,
    "extra_rbln_flags": {}
  },
  "artifact_rel_path": "rbln",
  "compiled_binary_blake3": "<blake3-hex>",
  "weights_inventory_blake3": "<blake3-hex>",
  "created_at": "2026-12-24T11:00:00Z"
}
```

- **2단계 기동·배포 검증 규칙**:
  - **오프라인 빌드/배포 검증 (`verify --full`)**: 컴파일 완료 시점 및 스토리지 동기화 Job에서 병렬 `BLAKE3`로 컴파일 바이너리와 가중치 전체 해시를 검증한다.
  - **Pod InitContainer 고속 검증 (`verify --fast`, 기본값)**: 대용량 가중치 전체 재해싱으로 인한 Pod 기동 병목을 막기 위해 `manifest.json` 무결성, `rebel_compiler_version`·`vllm_rbln_version` 일치 여부, 컴파일된 그래프 바이너리(`.rbln` / `.bin`)의 `compiled_binary_blake3`, 가중치 파일 목록·바이트 크기만 검증(목표 `< 2s`)하고 불일치 시 종료 코드 `1`로 기동을 차단한다.

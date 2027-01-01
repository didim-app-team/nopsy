# ARCHITECTURE.md

본 문서는 **Nopsy**(Rebellions NPU 기반 Rust LLMOps 플랫폼)의 **불변 계약사항(§1)**과 **컴포넌트 간 인터페이스 형태(§2~§3)**를 정의한다. 컴포넌트 내부 구현 상세와 빌드·테스트 명령은 각 서브디렉터리의 `DESIGN.md`에 기록한다.

---

## 1. 계약사항 (Invariants)

1. **단일 추론 런타임 및 명시적 `--model-impl` 원칙**: 모든 Rebellions NPU 추론 워크로드(`chat`, `embedding`, `rerank`, `audio_transcription`)는 `vllm-rbln`(`v0.12.1+`)으로만 서빙한다. `vllm-rbln` 레시피가 없는 `optimum-rbln`·PyTorch·Triton 전용 모델(CV, Diffusers, `ColPali`/`ColQwen2`, `BGE-M3` sparse/multi-vector 등)은 Nopsy 범위 밖이다. `vllm-rbln`의 `--model-impl auto`는 upstream과 달리 `transformers`를 우선 선택하므로 서빙 설정에서 `auto`를 금지하고 명시 지정한다 — `ATOM`(`RBLN-CA22`, `RBLN-CA25`)은 `--model-impl transformers`(`optimum`, 단일 프로세스 RSD 분할)만 사용하며, `Rebel100`(`RBLN-CR13`)은 지원 아키텍처에 `--model-impl vllm`(`torch.compile`)을 쓰되 Pooling(`--runner pooling` 임베딩·리랭커)·Whisper(`vllm-rbln[audio]`)·LoRA·`optimum` 전용 모델(`EXAONE-3.5/4.5`, `Qwen2.5/3-VL` 등)에는 `--model-impl transformers`를 사용한다. `SGLang`·`Ollama` 엔진은 별도로 구동하지 않으며 클라이언트 프로토콜 호환성은 `gateway` 계층에서만 제공한다.
2. **Cold Compile 회피 계약**: 컴파일 캐시 키 계산과 재사용 판정은 `vllm-rbln`(`VLLM_CACHE_ROOT`)에 위임하고 Nopsy는 별도 해시·매니페스트를 두지 않는다. 대신 `operator`는 서빙 Deployment를 선행 Warm-up `Job`이 동일 이미지·동일 서빙 옵션으로 공유 캐시 볼륨(RWX PVC)을 채운 뒤에만 스케일아웃한다. 클러스터는 이 PVC를 Bound 할 수 있는 RWX StorageClass를 제공해야 한다(§3.6, §3.10).
3. **단일 진입점 및 Zero-Trust 경계**: 외부·내부 클라이언트는 `vllm-rbln` Pod를 직접 호출할 수 없으며 반드시 `gateway`를 경유한다. 유효한 `VirtualKey` 인증, 테넌트별 토큰·동시성 쿼터 승인, 입력 가드레일 통과 없이는 업스트림 추론 요청을 전송하지 않는다. 예외는 진단 세션뿐이다. `admin`은 admin 토큰으로 인증된 요청에 한해, Service·카탈로그·InferencePool에 올라가지 않은 프로파일 Pod의 vLLM 포트와 파일 사이드카만 직접 호출한다(§1.13). `/start_profile`·`/stop_profile`은 `gateway`가 전달하지 않는다.
4. **스트리밍 안전성 및 PII 비노출 계약**: 입출력 가드레일은 SSE/NDJSON 청크 경계에 걸친 민감 문자열이 부분 유출되지 않도록 UTF-8 문자 경계를 보존하는 DFA Hold-back 버퍼링을 강제한다. Round-trip PII는 요청 단위 임시 키 기반 `HMAC-SHA256` Vault로 가명화하여 업스트림 모델에 원문이 전달되지 않게 하고 응답 스트림에서만 복원하며, **입출력 가드레일에서 PII 가명화 또는 마스킹(`REDACTED`)이 1건이라도 발생한 요청·응답은 모든 캐시 계층을 강제 우회(`BYPASS`)**한다. 감사 로그(`AuditRecord`)에는 프롬프트·응답 원문 및 API 시크릿을 절대 기록하지 않는다. `aura + nopsy` 홉 키(`vault_roundtrip: false`, §3.13)는 Vault 가명화·복원과 ML 인젝션 분류를 생략한다. 그 키에서도 입력·출력 가드레일은 시크릿·인젝션 패턴·정책 위반을 검사해 차단하고, 남은 PII가 보이면 두 번째 Vault를 열지 않고 차단한다. Function에 돌려주는 복원과 ML 분류는 Aura가 한다.
5. **테넌트·컨텍스트 격리 및 보수적 캐싱**: L1(`moka`), L2(`Valkey`), L3(`VectorStore`, 구현체 미정)의 모든 캐시 조회·저장은 `(tenant_id, model_alias, system_prompt_hash, tools_schema_hash, guard_policy_version)` 네임스페이스로 엄격히 격리한다. L3 시맨틱 캐시는 텍스트 전용 싱글턴 `chat` 질의에만 허용하고, 텍스트 전용 `embedding`은 L1·L2 Exact 캐시만 허용하며, `rerank`·`audio_transcription` 및 이미지·오디오가 포함된 요청은 캐시하지 않는다(§3.3, §3.9). `chat` 스트림은 정상 종료(`finish_reason == "stop"`)되지 않았거나 크기 상한을 초과하면 캐시에 저장하지 않는다. `nopsy-gateway`는 이 보수 규칙을 쓴다. Aura LLM Gateway가 `nopsy-cache`를 켤 때는 정책 프로파일 `aura`를 쓰며, 규칙은 §3.13이다.
6. **엔드포인트 단위 하드웨어 서킷브레이킹**: `telemetry`는 Kubelet 디바이스 할당 정보와 `RSMD` 상태를 결합해 **서빙 엔드포인트(Pod) 단위**로 상태를 판정한다. 할당된 카드 중 하나라도 `P6`이거나 ATOM의 `P10`(Thermal Throttling), CR13의 `P10`이면서 온도가 `throttle_temp_c` 이상, 또는 하트비트가 지연(`> 15s`)되면 가중치를 감쇠(`DEGRADED`)한다. CR13의 `P10`은 유휴일 수 있어 저온이면 정상으로 둔다. `P12`(ATOM System Abort/Hang)·`status == fault|not_found`·`TDR_EVENT`/`CP_EVENT`/`RSD_HARD_RESET` 발생 또는 하트비트 만료(`> 30s`) 시 가중치를 `0`으로 차단(`CIRCUIT_OPEN`)한다. 공식 `rbln_npu_health`는 `READY=0`, `BUSY`를 포함한 나머지가 `1`이므로 `health == 1`만으로 차단하지 않는다. 모든 할당 카드가 정상 상태(`P2`/`P4`/`P14` 및 `ready|busy`)로 연속 복구된 뒤에만 트래픽을 재개한다.
7. **2단계 라우팅 계약**: 라우팅은 **모델 선택(`ModelRouter`) → 엔드포인트 선택(`EndpointRouter`)** 순서로만 수행한다. `ModelRouter`는 요청 본문을 수정하지 않고 설정된 규칙과 폴백 체인으로 실제 모델을 결정한다. 모델 간 폴백은 클라이언트에 첫 바이트를 보내기 전에만 허용하며 스트리밍 도중에는 전환하지 않는다. 폴백 대상(1순위가 아닌 모델)이 생성한 응답은 캐시에 저장하지 않는다. Aura LLM Gateway도 같은 순서를 쓰며, `aura + nopsy` 홉에서는 Aura 1단이 고른 실제 모델 이름을 Nopsy 1단이 그대로 받는다(§1.14, §3.13). Aura의 `providers[]` 가용성 Fallback·circuit은 1단 다음에 Aura가 소유하고, 2단은 지금 시도하는 공급자 URL만 고른다. Aura는 `408`·`429`를 뺀 업스트림 `4xx`를 폴백하지 않고 클라이언트에 바로 반환한다.
8. **비동기 런타임 논블로킹 규칙**: `gateway`의 `tokio` I/O 워커 스레드에서는 CPU 집약 작업(ONNX 추론, 토크나이징, 대용량 해싱, 이미지 헤더 디코딩)이나 블로킹 호출을 직접 수행하지 않으며 유한 크기(bounded) 전용 실행 풀로 격리한다. 실행 풀 포화 또는 타임아웃 시 스테이지별 명시적 정책(보안 필터 기본값 `fail_closed`)을 따른다.
9. **태스크·모달리티 경계 및 미디어 비신뢰 원칙**: 모든 등록 모델과 가상 모델은 단일 `task`(`chat` | `embedding` | `rerank` | `audio_transcription`)와 허용 입력 `modalities`(`text`, `image`, `audio`)를 선언하며, 엔드포인트 태스크 불일치나 미허용 모달리티 입력은 업스트림 호출 전에 `400`으로 거절한다. 이미지 입력(`image_url`)은 SSRF 방지를 위해 인라인 `data:` URI와 명시적 허용 호스트(`allowed_image_hosts`)만 통과시키고 사설·메타데이터 IP 대역 연결을 차단한다(§3.9).
10. **서빙 리소스 단일 소유권 계약**: `vllm-rbln` 서빙 워크로드는 `NopsyModel` CR로만 선언하며, `operator`가 그 하위 리소스(DRA `ResourceClaimTemplate`, Warm-up `Job`, `Deployment`, `Service`, 컴파일 캐시 PVC, 모델 카탈로그 `ConfigMap`)의 유일한 생성·변경 주체다. 진단 세션 `NopsyProfile`의 프로파일 Pod·claim도 `operator`만 만든다(§1.13). NPU 제품과 `--model-impl`·장치 수·병렬화 조합이 `vllm-rbln` 제약(§1.1, §3.10)을 어기는 CR은 리소스를 만들기 전에 거절하고 `status`에 사유를 기록한다.
11. **재고 기반·카드 경계 정렬 배치 계약 (M7)**: 자동 배치(`spec.placement.mode: auto`)는 추측이 아니라 클러스터가 게시한 가속기 재고(DRA `ResourceSlice`)와 제품 사양표에만 근거한다. 하나의 RSD 그룹(텐서 병렬 단위)은 같은 카드 안에서 끝나는 배치를 우선하고, 카드를 넘어야 할 때도 노드 경계는 넘지 않는다. 카드 식별 정보를 얻을 수 없으면 카드 정렬을 가정하지 않고 사유를 `status`에 남긴다. 컴파일 전 메모리 적합 판정은 근사치이므로 최종 판정은 Warm-up `Job` 성공 여부로 하며, 수동 지정(`manual`)은 언제나 우선한다. 배치는 계획으로 끝나지 않고 실제 할당·실측과 대조해 `status.placement`에 기록하며(판정은 사용률이 아니라 지연 SLO 준수·KV 한계 근접/선점·Warm-up 측정 대비 열화이며, `tok/s/W` 판정은 RSMD 전력 연동 후속), 재배치(조각모음)는 새 위치가 Ready가 된 뒤에만 기존 Pod를 비우고 모델별 최소 가용 replica를 지킨다.
12. **관리 평면 비소유 편집 계약 (M8)**: `admin`은 자체 저장소를 두지 않고 기존 정본(키 `Secret`의 `keys.yaml`, `nopsy-routing` `ConfigMap`, `nopsy-placement-specs` `ConfigMap`, `NopsyModel` CR과 그 재배치 어노테이션, `NopsyProfile` CR과 그 워밍업 어노테이션)만 쓰며, 실제 반영은 `gateway` 핫 리로드와 `operator` 조정에 맡긴다. `admin`은 §1.10의 하위 리소스를 만들거나 고치지 않는다. 모든 쓰기는 소비자(`gateway`·`operator`)와 같은 검증 함수를 통과해야 하며 실패 시 쓰지 않는다. `VirtualKey` 시크릿은 발급 응답에서 한 번만 원문을 돌려주고 이후 어디에도(API 응답·로그·감사 기록) 원문·해시를 노출하지 않는다. `admin` 리스너는 공개 인그레스에 두지 않으며(ClusterIP 전용, §1.3) admin 토큰 없이는 조회도 거절한다. 모니터링은 외부 TSDB·디스크 영속 저장소를 두지 않고 `admin` 프로세스 내 **유한 크기 인메모리 링 버퍼**(기본 최근 `30m`, 이벤트 건수 상한 포함)에만 기동 시점부터 상시 수집·보관한다(`admin`은 단일 레플리카로 운용하며 재시작 시 버퍼는 초기화된다; 새 지표 계약을 만들지 않고 §3.5·§3.8·§3.10 지표를 그대로 쓴다). 프로파일 트레이스도 `admin` 디스크에 두지 않고 응답으로 바로 스트리밍한다.
13. **RBLN Profiler 진단 세션 계약 (M9)**: 평소 서빙 `NopsyModel`에는 profile 필드를 두지 않는다. 진단은 `NopsyProfile` 세션 하나로만 열며, 클러스터의 활성 세션은 하나다. 프로파일 Pod는 대상 모델과 같은 이미지·서빙 인자·컴파일 캐시·병렬화를 쓰고 시작 전에 `RBLN_PROFILER=1`과 `RBLN_PROFILER_DIR`만 추가한다. Warm-up Job과 서빙 Deployment에는 이 값을 넣지 않는다. 녹화는 Ready 이후 측정과 다른 워밍업이 끝난 뒤 `POST /start_profile`부터 `POST /stop_profile`까지이며, 결과 `.pb`는 `stop`이 반환된 뒤에만 받는다. 세션이 끝나면 Pod와 claim을 지우고, replica를 줄였으면 되돌린다. 기본 TTL은 30분이다.
14. **공유 파이프라인 crate 계약 (계획)**: 가드레일·응답 캐시의 구현 정본은 `nopsy-guardrail`·`nopsy-cache`다. `nopsy-route`는 Nopsy 카탈로그·헬스 라우팅 구현이며 Aura는 소비하지 않는다. trait 정본은 `nopsy-common`이다. `nopsy-gateway`는 세 crate를, Aura LLM Gateway는 `nopsy-guardrail`·`nopsy-cache`와 `nopsy-common` trait을 가져다 빌드하며, 게이트웨이 바이너리를 하나로 합치지 않는다. Aura의 `ModelRouter`·`EndpointRouter`는 Aura가 구현한다. 인증·쿼터·메트릭·Aura `$` 예산·NPU telemetry는 공유하지 않는다. 라우팅은 §1.7대로 `ModelRouter` 다음에 `EndpointRouter`만 수행한다. 클라이언트가 처음 만나는 게이트웨이가 응답 캐시와 PII Vault 왕복을 소유한다. Aura가 앞에 있어도 `nopsy-gateway`는 VirtualKey 인증·토큰 쿼터·입력 가드레일 검사를 생략하지 않는다(§1.3). 그 홉에서 응답 캐시는 Aura만 쓰고 Nopsy 캐시는 끈다. Aura 홉 키는 Vault 가명화·복원과 ML 분류를 생략한다(§1.4). Aura는 테넌트마다 Nopsy VirtualKey를 붙이고, 이미 고른 실제 모델 이름을 넘기면 Nopsy 1단은 그 이름을 그대로 받는다. 홉 키의 `allowed_models`는 그 실제 이름을 허용한다. 매핑이 없는 테넌트는 `403`으로 거절한다. `chat`과 `embeddings`는 같은 홉 규칙을 쓴다. NPU Pod 선택은 Nopsy 2단만 한다. 형태는 §3.13.

---

## 2. 시스템 토폴로지 및 컴포넌트 경계

Nopsy는 Kubernetes(RBLN Cloud Native Stack, `RCNS` + Dynamic Resource Allocation/`rebellions.ai/npu`) 클러스터 위에서 아래 크레이트 및 배포 컴포넌트로 구성된다.

| 컴포넌트 | 경로 (예정) | 언어 / 런타임 | 책임 경계 |
|----------|-------------|---------------|-----------|
| `common` | `crates/nopsy-common/` | Rust 라이브러리 | 컴포넌트 간 공유 도메인 스키마(`CanonicalRequest`[`chat`·`embedding`·`rerank`·`audio_transcription`], `ModelSpec`, `NpuEndpointHealthSnapshot`, `AuditRecord`), 해시 규약, 핵심 플러그인 trait 정의 |
| `guardrail` (계획) | `crates/nopsy-guardrail/` | Rust 라이브러리 | 입출력 가드레일·미디어 SSRF 검증 구현. `nopsy-gateway`와 Aura LLM Gateway가 공유(§1.14) |
| `cache` (계획) | `crates/nopsy-cache/` | Rust 라이브러리 | 응답 캐시 정책·Exact/시맨틱 저장 구현. Valkey·`ml-onnx`는 feature(§1.14) |
| `route` (계획) | `crates/nopsy-route/` | Rust 라이브러리 | Nopsy `ModelRouter`·`EndpointRouter` 구현. NPU 헬스 라우팅은 feature `health`. Aura는 이 crate를 소비하지 않고 trait만 구현(§1.14) |
| `proto` | `crates/nopsy-proto/` | Rust (`tonic`, `prost`) | 벤더링된 `rbln_services.proto` 스키마 및 gRPC 생성 코드 버전 관리 |
| `gateway` | `crates/nopsy-gateway/` | Rust (`axum`, `hyper`, `tokio`) | OpenAI·Cohere Rerank·Ollama 호환 인그레스, `VirtualKey` 인증·쿼터·일 단위 사용량 집계·Prometheus 메트릭. 가드레일·캐시·라우팅 구현은 공유 crate를 주입한다(§1.14, 추출 전에는 `gateway` 내부 모듈) |
| `telemetry` | `crates/nopsy-telemetry/` | Rust (`tonic`, OTel) | 노드별 `RSMD` gRPC 및 Kubelet `PodResourcesLister` 수집, Pod별 NPU 상태 스냅샷을 `Valkey`로 발행, Prometheus/OTLP 메트릭 익스포트 |
| `operator` | `crates/nopsy-operator/` | Rust (`kube-rs`, `k8s-openapi`) | `NopsyModel`·`NopsyProfile` CRD 정의·검증, NPU 제품별 서빙 인자·DRA claim 매핑, Warm-up `Job` → `Deployment` 순서 제어, 모델 카탈로그 `ConfigMap` 생성, (M6) llm-d 기반 P/D 풀 렌더링, (M9) 진단 세션 Pod |
| `admin` (M8) | `crates/nopsy-admin/` | Rust (`axum`, `kube-rs`) | 관리 API: 사용량·키·NPU·모델 조회, 키 `Secret`·`nopsy-routing`·`NopsyModel`·`NopsyProfile` 편집(§1.12, §3.11), 프로파일 Pod 진단 호출·트레이스 스트리밍(§1.13), 콘솔 정적 파일 서빙 |
| `console` (M8) | `frontend/` | TypeScript (React, Vite) | 관리 콘솔 SPA. `admin` API만 호출하며 빌드 산출물은 `admin` 이미지에 포함. Profile 탭이 진단 세션을 연다 |
| `deploy` | `deploy/k8s/base/` | Kustomize (K8s) | `NopsyModel`·`NopsyProfile` CRD·`operator`·`gateway`·`telemetry`·`Valkey` 매니페스트와 태스크별 `NopsyModel` 샘플(LLM·VLM·Pooling·Whisper). 하부 클러스터·드라이버·NPU Operator(DRA)는 Rebellions `RCNS`가 제공하며 Nopsy 범위 밖이다. |

---

## 3. 컴포넌트 간 인터페이스 형태

### 3.1 Client ↔ `gateway` HTTP/SSE 인터페이스

`gateway`는 공개 인그레스 포트에서 OpenAI 호환 및 Ollama 호환 엔드포인트를 노출하고 내부 정규화 타입으로 변환해 처리한다(`POST /v1/responses`는 MVP 범위에서 제외한다).

- **OpenAI 및 Rerank 호환 경로**:
  - `POST /v1/chat/completions` (`task == chat`; 텍스트 및 `image` 모달리티 허용 모델의 `image_url` VLM 지원. 단건 JSON 및 `stream: true` SSE; 스트리밍 호출 시 토큰 정산을 위해 `stream_options: {"include_usage": true}` 강제 주입)
  - `POST /v1/embeddings` (`task == embedding`; 텍스트 입력 및 `Qwen3-VL-Embedding` 등 멀티모달 임베딩의 `messages` 내 `image_url` 지원, 업스트림 `--runner pooling` 프록시)
  - `POST /v1/rerank` (`task == rerank`; Cohere·Jina·vLLM 호환 `{"model","query","documents","top_n"}` 스키마 및 `Qwen3-VL-Reranker` 멀티모달 문서 지원, 업스트림 `/v1/rerank` 프록시)
  - `POST /v1/audio/transcriptions` (`task == audio_transcription`; `multipart/form-data` 오디오 파일 업로드, 업스트림 `vllm-rbln[audio]` `/v1/audio/transcriptions` 프록시)
  - `GET /v1/models` (실제 모델·가상 모델 카탈로그와 확장 필드 `x_nopsy_task`, `x_nopsy_modalities` 반환)
- **Ollama 호환 경로** (`vllm-rbln` 백엔드로 프록시 변환):
  - `POST /api/chat` (`stream` 기본값 `true` NDJSON ↔ 내부 SSE 청크 양방향 변환, `images` base64 배열 → `data:` URI `image_url` 변환 포함)
  - `POST /api/generate` (`images` base64 변환 포함)
  - `POST /api/embed`
  - `GET /api/tags` (`task`가 `chat` 또는 `embedding`인 모델만 반환)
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
- **`vault_roundtrip`**: 생략하거나 `true`면 §1.4 Vault 가명화·복원을 한다. `aura + nopsy` 홉 키만 `false`로 둔다(§3.13). `false`여도 시크릿·인젝션·정책 차단과 미디어 SSRF는 유지하고, Nopsy ML 분류는 끈다.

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
  "semantic_cache_enabled": true,
  "vault_roundtrip": true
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
  - 집계 조회 API·UI는 `admin`(§3.11, M8)이 제공한다. 장기 보관·정밀 분석은 `AuditRecord` 외부 수집(OTLP Log)에 위임한다.

### 3.3 3계층 캐시 키 및 벡터 페이로드 스키마

이 절은 `nopsy-gateway`와 `nopsy-cache` 프로파일 `nopsy`다. Aura LLM Gateway는 §3.13 프로파일 `aura`를 쓴다.

- **캐시 강제 우회(`BYPASS`) 조건**:
  1. 입력 가드레일이 `BLOCKED` 또는 `REDACTED`(Round-trip PII/시크릿 감지 1건 이상)로 판정한 요청.
  2. `Cache-Control: no-cache`·`no-store` 헤더 포함 또는 `temperature > cache_max_temperature`(기본 `0.0`) 비결정적 샘플링 요청. `temperature`를 생략한 `chat` 요청은 서버 기본값(비결정)으로 간주해 우회한다.
  3. `rerank`·`audio_transcription` 태스크 요청, 또는 `image`·`audio` 모달리티 입력이 1개 이상 포함된 요청(§1.9, §3.9).
  4. **L3 시맨틱 캐시 한정 추가 우회**: `embedding` 태스크 요청(L1·L2 Exact만 허용), 멀티턴 `chat` 대화(`user` 역할 메시지 2개 이상 또는 `tool` 역할 메시지 포함) 및 `tool_choice != "none"` 요청은 L1·L2 Exact 캐시만 조회하고 L3는 `BYPASS`한다.
  5. 폴백으로 1순위가 아닌 모델에 라우팅된 요청(§1.7), Ollama 프로토콜 요청(M4.1 범위 밖; OpenAI 호환 경로만 캐시).
- **쿼터와의 관계**: 캐시 조회는 쿼터 승인 이후에 수행하므로 RPM·동시성 한도는 적중에도 적용되고, 선차감 토큰은 환불되며 `requests`·`cache_hits`만 집계된다(§3.2).
- **적재(Write) 허용 조건**: 출력 가드레일 개입이 `ALLOW`(또는 출력 스캔 비대상 태스크)이고, `chat`은 `finish_reason == "stop"`, 텍스트 전용 `embedding`은 `200 OK`로 정상 완결되었으며, 직렬화 응답 크기가 `max_cacheable_response_bytes`(기본 `262144` 바이트) 이하인 응답만 캐시에 저장한다.
- **네임스페이스 해시 (`namespace_hash`)**:
  - `SHA256(tenant_id || "\0" || task || "\0" || model_alias || "\0" || system_prompt_hash || "\0" || tools_schema_hash || "\0" || guard_policy_version)` (`embedding`은 `system_prompt_hash`·`tools_schema_hash`를 빈 값으로 고정)
- **L1 (`moka`) & L2 (`Valkey`) Exact 키**:
  - `chat`: `nopsy:cache:v1:{namespace_hash}:{SHA256(normalized_messages || canonical_sampling_params || stream)}` — `canonical_sampling_params`는 본문에서 `model`·`messages`·`tools`(→ `tools_schema_hash`)·`stream`·`stream_options`·`user`·`metadata`를 뺀 **나머지 모든 필드**의 정렬 JSON이다(`temperature`, `top_p`, `max_tokens`/`max_completion_tokens`, `stop`, `response_format`, `tool_choice`, `seed` 필수 포함. 허용 목록 방식은 `n`·`logprobs`·`frequency_penalty` 등 출력에 영향을 주는 새 필드가 키에서 빠지는 오염을 만들 수 있다). `stream` 여부는 키에 포함한다(스트림 적중은 저장된 SSE를 그대로 리플레이하고, 비스트리밍 적중은 저장된 JSON을 반환한다). `normalized_messages`는 문자열 콘텐츠의 앞뒤 공백 제거·`\r\n`→`\n`·텍스트 파트 배열의 문자열 병합을 적용한 `messages` JSON이다.
  - `embedding` (텍스트 전용): `nopsy:cache:v1:{namespace_hash}:{SHA256(normalized_inputs || encoding_format || dimensions)}` (`normalized_inputs`: `input`을 항상 배열로 만들고 각 문자열의 앞뒤 공백을 제거, `encoding_format` 기본 `float`)
  - `guard_policy_version`은 `{key.guard_policy_id}@{cache.guard_policy_version}`이다. 가드레일 규칙을 바꾸면 설정의 버전을 올려 기존 항목을 무효화한다.
  - L1은 응답 바이트 가중치 상한·TTL, L2는 TTL(`SET EX`)을 쓴다. L2 적중은 L1에 승격한다. 저장 값은 1바이트 종류 태그(`J`=JSON, `S`=SSE) + 응답 본문이다. L2 장애는 Miss로 취급하고 요청을 막지 않는다.
- **L3 (`VectorStore` trait) Semantic Entry 및 만료 처리**: 구현체(Valkey Search / pgvector / 프로세스 내 HNSW / Qdrant)는 벤치마크로 확정한다([ROADMAP.md](ROADMAP.md) §3). M4.2의 **잠정 구현체는 프로세스 내 평면(brute-force) 코사인 검색**이며(외부 서비스 없음·레플리카 간 벡터 비공유, 응답 본문은 Valkey로 공유), trait 경계 덕분에 확정 후 교체한다. 어떤 구현체든 아래 계약을 만족해야 한다.
  - **적용 범위**: 키의 `semantic_cache_enabled == true`, `chat`, 역할이 `system`/`developer`/`user`뿐이고 `user`가 정확히 1개인 텍스트 전용 싱글턴, `tool_choice`가 없거나 `none`, 그리고 L1·L2 Exact 판정이 `Eligible`이며 L1·L2가 미적중일 때만 조회한다. 질의 텍스트는 그 `user` 메시지(정규화)이며 `system`·`tools`는 네임스페이스가 구분한다.
  - **L3 네임스페이스**: 벡터 필터의 `namespace_hash`는 `SHA256(exact_namespace_hash || canonical_sampling_params || stream)`이다. 샘플링·`max_tokens`·`response_format`·`stream`이 다른 요청의 응답을 재사용하면 계약이 깨지므로 Exact 키보다 느슨한 것은 질의 텍스트(임베딩 유사도)뿐이다.
  - **예산·장애**: 임베딩은 `embed_timeout_ms`(기본 `100`) 안에 끝나야 하며 초과·오류는 L3 Miss로 처리하고 요청은 계속 진행한다(`MISS`). 적중 시 `x-nopsy-cache-status: HIT_L3`, 쿼터는 Exact 적중과 동일하게 환불·집계한다.
  - **적재**: Exact 적재 조건(§위)을 통과한 응답만 본문 blob(`nopsy:cache:blob:<sha>`, L2 `CacheStore`, TTL `l3_ttl_secs`)과 벡터 엔트리(`expires_at = now + l3_ttl_secs`)로 저장한다. 조회 시 재사용한 임베딩을 그대로 쓴다.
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
- **기본 정책 (M3.1)**: 입력 — 시크릿(`secret_*`: OpenAI·AWS·GitHub·Slack·Google API 키, PEM 개인키 헤더, Nopsy `VirtualKey`)은 `BLOCKED`(`400 input_policy_violation`, 원문은 어디에도 남기지 않음), PII(`KR_RRN`[날짜 검증 + 체크섬 또는 하이픈 형식]·`KR_PHONE`·`CARD`[Luhn]·`EMAIL`·`US_SSN`·`IBAN`[mod97])는 Vault 토큰으로 가명화(`REDACTED`), 비가시 문자(`U+200B`·`U+2060`·`U+FEFF`·`U+180E`·`U+00AD`·양방향 제어 `U+202A–202E`/`U+2066–2069`·태그 `U+E0001–E007F`)는 제거(`REDACTED`; `ZWJ`는 이모지 때문에 유지). 출력 — Vault 토큰은 원문으로 복원하고(복원된 텍스트는 재검사하지 않음), 새로 나타난 시크릿은 `BLOCKED`, 새로 나타난 PII는 `[REDACTED:<TYPE>]`로 마스킹(`REDACTED`). 숫자형 패턴은 앞뒤가 ASCII 숫자(IBAN은 영숫자)이면 일치로 보지 않는다. 비스트리밍 출력이 `BLOCKED`이면 `400 output_policy_violation`을 반환한다.
- **검사 대상 텍스트 필드(입력)**: `chat` — `messages[].content`(문자열 또는 `type: text` 파트), `messages[].tool_calls[].function.arguments`, `prompt`; `embedding` — `input`(문자열·문자열 배열)과 `messages`; `rerank` — `query`, `documents`(문자열 또는 `{text}`); `audio_transcription` — `prompt`. 출력은 `chat`의 `choices[].message.content`·`choices[].text`·스트림 `delta.content`, STT의 `text`·`segments[].text`이며(추가: `reasoning_content`·툴 호출 `arguments`) `embedding`·`rerank` 출력은 검사하지 않는다.
- **UTF-8 보존 스트리밍 Hold-back 규칙**: SSE/NDJSON 파서가 추출한 텍스트 델타를 DFA 스캐너에 투입하되, 부분 일치(`live`) 접미 구간은 보류 버퍼에 유지하고 불일치 확정(`dead`) 구간만 **유효한 UTF-8 문자 경계** 단위로 잘라 클라이언트에 플러시한다. 일치 직후에도 더 길어질 수 있으면(`live`) 보류하며, 분할 위치와 무관하게 결과가 같아야 한다.
- **ONNX 추론 예산**: ML 분류기(`ml-onnx` feature)는 INT8 양자화 모델을 기본으로 사용하며, 전용 스레드풀 대기 포함 최대 타임아웃(기본 `50ms`) 초과 시 스테이지 정책(`fail_closed` 기본)에 따라 처리한다.
- **감사 이벤트 (`AuditRecord`, NDJSON / OTLP Log)**:

```json
{
  "timestamp": "2026-12-24T11:33:00Z",
  "request_id": "0193f8...",
  "tenant_id": "ten_core",
  "key_id": "vk_01j...",
  "protocol": "openai_chat",
  "task": "chat",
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
  "model_name": "exaone-3.5-32b",
  "serving_role": "agg",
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

- **RSMD 필드 가용성과 판정 대체 규칙**: 벤더링한 `rbln_services.proto`(`crates/nopsy-proto`)의 `DeviceInfo`는 온도·전력·메모리·사용률·`err_status`만 제공하고 `p_state`·`rbln_npu_health` 필드가 없다. 해당 필드가 없는 RSMD 응답에서는 `p_state`·`rbln_npu_health`를 비워 두고(`null`), 판정을 ① `err_status == FAILED` 또는 목록 누락 → `fault`/`not_found`, ② 이벤트 스트림(`TDR_EVENT`·`CP_EVENT`·`RSD_HARD_RESET`), ③ 온도가 `throttle_temp_c`(기본 `85.0`) 이상이면 Thermal Throttling 상당(`DEGRADED`)으로 대체한다. `p_state`·`health`가 포함된 SDK proto로 교체되면 아래 전이 규칙이 그대로 우선 적용된다. 이 필드 가용성은 실제 RSMD로 검증해야 하며([ROADMAP.md](ROADMAP.md) §3 항목 9) 이벤트(`last_fault_event`)는 발생 후 `30s` 동안만 스냅샷에 실리고 이후는 복구 머신이 래치한다. 할당 디바이스를 하나도 식별하지 못한 Pod는 `DEGRADED`로 둔다.
- **상태 전이 및 Staleness 계약 (`routing_state`)**: 즉시 판정(`classify`)과 복구 머신(`RecoveryMachine`)은 스냅샷 생산자인 `telemetry`가 수행하고, 스냅샷 경과 시간(Staleness)은 소비자인 `gateway`가 판정한다.
  - `HEALTHY` (`weight_multiplier = 1.0`): 할당된 모든 디바이스가 `P2`/`P4`/`P14`, CR13의 저온 `P10`(유휴), `status`가 `ready` 또는 `busy`이며 스냅샷 경과 시간이 `<= 15s`. `rbln_npu_health`는 BUSY일 때 `1`이므로 정상 판정에 쓰지 않는다.
  - `DEGRADED` (`weight_multiplier = 0.25`): 할당된 디바이스 중 하나 이상이 `P6`, ATOM의 `P10`, CR13의 `P10`이면서 온도 `>= throttle_temp_c`, `vllm_queue_waiting`이 소프트 임계치를 초과하거나, 스냅샷 경과 시간이 `15s < age <= 30s`(Heartbeat 지연).
  - `CIRCUIT_OPEN` (`weight_multiplier = 0.0`): 할당된 디바이스 중 하나라도 `P12`(ATOM System Abort/Hang), `status == fault|not_found`, `TDR_EVENT`·`CP_EVENT`·`RSD_HARD_RESET` 수신, 또는 스냅샷 경과 시간 `> 30s`/Valkey 키 만료 시 즉시 전환. `rbln_npu_health == 1`은 BUSY를 포함하므로 단독 차단 조건이 아니다. 이후 연속 6회(`30s`) 정상 스냅샷 확인 시 `DEGRADED`를 거쳐 `HEALTHY`로 복귀.
- **Prefix-Affinity(Sub-block 정렬) 및 KV 압박·핫스팟 방지 라우팅 규칙**:
  - KV 프리픽스 캐시가 없는 `embedding`·`rerank`(`--runner pooling`) 및 `audio_transcription` 태스크는 항상 `HEALTHY` 풀 내 **Least-Loaded (`vllm_queue_waiting + local_inflight` 최소)** 엔드포인트로 라우팅한다.
  - P/D 분리 모델(M6)은 `gateway`가 llm-d `InferencePool` 진입점으로 전달하고, 풀 내부 Pod 선택은 `--kv-events-config` 실시간 sub-block 캐시 이벤트를 구독하는 llm-d EPP에 위임한다(§3.10).
  - AGG `chat` 태스크는 **대화 간 안정적인 앵커 프리픽스**(`tools` 정규화 JSON + 선두 `system`/`developer` 메시지 텍스트, 첫 `user`/`assistant` 메시지 이전까지; 이미지 바이트 제외)를 모델의 `sub_block_size` 토큰(`ApproxTokenEstimator` 기준 바이트/3) 경계로 내림 절삭(floor)한 구간이 `64` 바이트 이상일 때 `prefix_hash = fnv1a_64(aligned_prefix)` 기반 Bounded-Load 해싱(Rendezvous/HRW, 부하 상한 `ceil(1.25 × (총부하+1) / 엔드포인트 수)`)으로 라우팅한다. 턴마다 커지는 누적 대화 전체를 해싱하면 같은 대화의 다음 턴이 다른 Pod로 흩어져 prefix 캐시 재사용이 깨지므로, 모든 턴과 같은 시스템 프롬프트를 쓰는 대화가 공유하는 앵커만 해싱한다(`64` 바이트 미만, 즉 빈 시스템 프롬프트 등은 **Least-Loaded**). 선택된 엔드포인트의 `vllm_kv_cache_usage_pct >= 90.0`이거나 부하 상한을 넘으면 HRW 차순위 엔드포인트로 우회하고, 후보가 모두 그러하면 Least-Loaded로 폴백한다. 후보 풀은 `HEALTHY`가 하나라도 있으면 `HEALTHY`만, 없으면 `DEGRADED`만 쓴다(`CIRCUIT_OPEN`은 항상 제외).

### 3.6 컴파일 캐시 운영 계약 (`vllm-rbln` 네이티브 캐시)

- **캐시 키·재사용 판정은 `vllm-rbln`이 소유한다.** 키에는 `max_model_len`, `block_size`, `max_num_seqs`, `max_num_batched_tokens`, `kv_cache_dtype`, `transformers`의 RSD 디바이스 수(`--rbln-num-devices-per-local-rank`)와 `vllm`의 TP/PP/DP, 멀티모달 비전 인코더 설정(`--additional-config` 내 `optimum_overrides.visual`: `num_devices`, `max_seq_len` 및 `--mm-processor-kwargs`의 `min_pixels`·`max_pixels`), Pooling 설정(`--runner pooling`, `--pooler-config`), 가중치 식별자(HF 커밋), `rebel-compiler` major.minor 버전, NPU 타입 등이 포함된다(`vllm-rbln 0.12.1` 기준, 버전마다 규칙이 바뀔 수 있으므로 Nopsy는 이 계산식을 복제하지 않는다). 저장 위치는 `VLLM_CACHE_ROOT`(`vllm` 구현: `rbln/*.bin`, `transformers` 구현: `compiled_models/<name>/*.rbln`)이다.
- **공유 볼륨**: 같은 역할의 모든 서빙 Pod는 하나의 `ReadWriteMany` PVC를 `VLLM_CACHE_ROOT`로 마운트한다. Warm-up `Job`과 서빙·프로파일 Pod는 이 PVC를 읽기·쓰기로 연다. PVC는 Helm/Kustomize 삭제 시에도 보존(`resource-policy: keep` 상당)한다.
- **RWX StorageClass**: `compileCache.storageClassName`이 가리키는 StorageClass는 `ReadWriteMany`를 지원해야 한다. 생략하면 클러스터 기본 StorageClass를 쓴다. K3s 기본 `local-path`는 RWX를 만들지 못하므로, 1노드는 로컬 디스크 NFS, 2노드 이상은 NAS를 `csi-driver-nfs`로 제공한다. 절차는 `deploy/SETUP.md`.
- **Warm-up `Job` → 서빙 `Deployment` 순서** (`operator`가 수행, §3.10): 최초 배포 또는 모델·서빙 옵션·SDK 버전 변경 시, 서빙과 **동일한 이미지·동일한 서빙 옵션**으로 replica 1의 Warm-up `Job`(서버 기동 후 warm-up 완료 시 종료; 캐시는 warm-up 성공 후에만 저장됨)을 먼저 실행하고, 완료 후 Deployment를 목표 replica로 확장한다.
- **무효화 규칙**: `rebel-compiler` major.minor 또는 캐시 키 옵션이 바뀌면 재컴파일이 발생하므로 Warm-up `Job`을 다시 실행한다. 캐시 용량 초과(`Disk quota exceeded`)에 대비해 PVC 크기를 모델 크기·PP 정도에 맞춰 사전 산정한다.

### 3.7 `ModelRouter` 모델 카탈로그·가상 모델·규칙·폴백 계약

- **설정 공급**: 실제 모델 카탈로그(`models`)는 `operator`가 `NopsyModel` CR로부터 생성하는 `ConfigMap`(`nopsy-model-catalog`, 키 `models.yaml`)이고, 가상 모델은 운영자가 관리하는 `ConfigMap`(`nopsy-routing`, 키 `virtual_models.yaml`, 최상위 `virtual_models:` 목록)이다. `gateway`는 두 파일을 `keys.yaml`과 같은 방식(`notify` + `ArcSwap`)으로 무중단 핫 리로드하며, 카탈로그에 없는 모델을 가리키는 가상 모델 타깃은 로드 시 거부한다. 아래 예시는 두 파일을 합쳐 보인 것이다.
- **태스크·모달리티 일치 검사**:
  - 모든 `models`와 `virtual_models`는 `task`(`chat` | `embedding` | `rerank` | `audio_transcription`, 기본 `chat`)를 가지며, `virtual_models`의 모든 `targets`는 동일한 `task`여야 한다(설정 로드 시 검증).
  - 호출된 HTTP 경로의 태스크와 모델 `task`가 다르거나, 요청에 포함된 입력 모달리티(`image`, `audio`)가 대상 모델의 `modalities`(기본 `[text]`)에 없으면 `400`(`code: "unsupported_task_or_modality"`)을 반환한다.
- **해석 순서**:
  1. 요청 `model`이 실제 모델이면 그대로 사용하고, 가상 모델이면 `rules`를 위에서부터 평가해 **처음 일치한 규칙**의 `targets`를 쓴다. 일치하는 규칙이 없으면 `default_targets`를 쓴다.
  2. `targets` 중 요청 모달리티를 지원하지 않는 모델과 `max_model_len < 추정 입력 토큰(이미지 토큰 포함) + max_tokens`인 모델은 제외한다.
  3. 남은 `targets`를 `tier`(기본 `0`) 오름차순으로 시도한다. 같은 `tier`에 여러 모델이 있으면 `weight`(기본 `1`) 비율로 하나를 고르고(요청 ID 해시 기반이라 같은 요청은 항상 같은 결과), 실패하면 다음 `tier`로 넘어간다. 후보 수는 `max_fallback_attempts + 1`개로 제한된다. `max_model_len` 필터는 가상 모델 타깃에만 적용한다(실제 모델 직접 지정 시 `vllm`이 판정). 필터 후 타깃이 남지 않으면 `400`(`context_length_exceeded`).
- **규칙 조건 (모두 AND, 생략 시 무조건 일치)**: `min_input_tokens`, `max_input_tokens`(`TokenEstimator` 기준), `has_tools`, `has_images`, `tenant_ids`, `route_hint`(요청 헤더 `x-nopsy-route-hint` 값과 일치).
- **폴백 트리거**: 대상 모델의 모든 엔드포인트가 `CIRCUIT_OPEN`, 업스트림 연결 실패·타임아웃, 응답 헤더 전 `429`/`5xx`. `4xx`(`429` 제외)는 폴백하지 않고 그대로 반환한다. 시도 횟수는 `max_fallback_attempts`(기본 `2`)로 제한한다.
- **쿼터·캐시와의 관계**:
  - `VirtualKey.allowed_models`는 클라이언트가 요청한 이름(가상 모델 포함)으로 검사한다. 가상 모델을 허용받으면 그 대상 모델 사용도 허용된다.
  - TPM 정산은 실제 사용량(`usage`, §3.9 참조) 기준이다.
  - 캐시 네임스페이스의 `model_alias`는 요청한 이름을 쓰고, 1순위 대상이 생성한 응답만 저장한다(§1.7).

```yaml
models:
  - name: exaone-3.5-32b
    task: chat
    modalities: [text]
    model_impl: transformers
    max_model_len: 32768
    sub_block_size: 512
  - name: qwen3-vl-8b
    task: chat
    modalities: [text, image]
    model_impl: transformers
    max_model_len: 262144
    mm_limits: { max_images: 4, max_image_bytes: 10485760, max_pixels: 4194304 }
  - name: bge-m3
    task: embedding
    modalities: [text]
    model_impl: transformers
    max_model_len: 8192
  - name: qwen3-vl-embedding-2b
    task: embedding
    modalities: [text, image]
    model_impl: transformers
    max_model_len: 32768
    mm_limits: { max_images: 4, max_image_bytes: 10485760, max_pixels: 4194304 }
  - name: bge-reranker-v2-m3
    task: rerank
    modalities: [text]
    model_impl: transformers
    max_model_len: 8192
  - name: whisper-large-v3-turbo
    task: audio_transcription
    modalities: [audio]
    model_impl: transformers
    max_model_len: 448

virtual_models:
  - name: auto-chat
    task: chat
    max_fallback_attempts: 2
    rules:
      - name: vision
        when: { has_images: true }
        targets:
          - { model: qwen3-vl-8b, tier: 0 }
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
- **라벨 카디널리티 규칙**: 허용 라벨은 `tenant_id`, `task`, `model`(`resolved_model`), `protocol`, `cache_status`, `stage`, `action`, `reason`, `status_class`로 한정한다. `key_id`·`request_id`·프롬프트 파생 값은 라벨로 쓰지 않는다(키 단위 사용량은 §3.2 `nopsy:usage:*` 및 `AuditRecord`).

| 메트릭 | 타입 | 라벨 |
|--------|------|------|
| `nopsy_requests_total` | counter | `tenant_id`, `task`, `model`, `protocol`, `status_class`, `cache_status` |
| `nopsy_tokens_total` | counter | `tenant_id`, `task`, `model`, `type`(`prompt`\|`completion`) |
| `nopsy_request_duration_seconds` | histogram | `task`, `model`, `protocol` |
| `nopsy_ttft_seconds` | histogram | `model` |
| `nopsy_guardrail_actions_total` | counter | `stage`(`input`\|`output`), `action`(`ALLOW`\|`REDACTED`\|`BLOCKED`) |
| `nopsy_quota_rejections_total` | counter | `tenant_id`, `reason`(`rpm`\|`tpm`\|`inflight`\|`daily_budget`) |
| `nopsy_model_fallbacks_total` | counter | `from_model`, `to_model` |
| `nopsy_inflight_streams` | gauge | `tenant_id` |

NPU·`vllm` 메트릭은 `telemetry`(§3.5)가 별도로 노출하며 `gateway`는 이를 중복 수집하지 않는다.

### 3.9 태스크·모달리티별 게이트웨이 처리 및 미디어 보안 계약

Rebellions Model Zoo(`rbln-model-zoo v0.12.1`) 및 `vllm-rbln 0.12.1` 정식 레시피 기준 5종 워크로드는 아래 규약으로 처리한다.

| 워크로드 (`task` + `modalities`) | 대표 RBLN 레시피 모델 | 엔드포인트 및 런타임 경로 | 가드레일 범위 | 캐시 정책 | 쿼터·사용량 정산 |
|----------------------------------|-----------------------|---------------------------|---------------|-----------|------------------|
| **Text LLM** (`chat`, `[text]`) | `EXAONE-3.5`, `A.X-4.0-Light`/`K2`, `DeepSeek-V3.2`/`R1-Distill`, `Qwen2.5/3`, `Llama-3.1/3.3`, `Midm-2.0` | `/v1/chat/completions`, `/api/chat`, `/api/generate` (`vllm`[CR13] \| `transformers`[공통]) | 입력 + 스트리밍 출력 (PII Vault·ONNX) | L1·L2 Exact + 싱글턴 L3 Semantic | 입력 선차감 → `usage` 입력+출력 정산 |
| **VLM** (`chat`, `[text, image]`) | `EXAONE-4.5-33B`, `Qwen2.5/3-VL`, `Qwen3.5~3.8`, `Gemma-3/4`, `Llama-Guard-4-12B`, `Llava`, `Pixtral`, `SmolVLM` | `/v1/chat/completions`, `/api/chat`, `/api/generate` (`vllm`[CR13 일부] \| `transformers`[공통]) | 텍스트 파트 입력 + 스트리밍 출력 | 강제 `BYPASS` | 텍스트 + 이미지 픽셀 보수적 선차감 → `usage` 정산 |
| **Embedding** (`embedding`, `[text]` \| `[text, image]`) | `bge-m3`(dense), `multilingual-e5-base`, `Qwen3-Embedding`, `Qwen3-VL-Embedding-2B/8B` | `/v1/embeddings`, `/api/embed` (`--runner pooling`, `transformers`) | 텍스트 입력 스캔 (출력 스캔 생략; `REDACTED` 시 원문 대신 가명 텍스트 임베딩) | 텍스트 전용은 L1·L2 Exact 허용, 이미지 포함 시 `BYPASS` | 입력 토큰만 선차감·정산 (`completion_tokens = 0`) |
| **Reranker** (`rerank`, `[text]` \| `[text, image]`) | `bge-reranker-v2-m3`/`base`/`large`, `Qwen3-Reranker`, `Qwen3-VL-Reranker-2B/8B` | `/v1/rerank` (`--runner pooling`, `transformers`) | `query`·`documents` 텍스트 입력 스캔 (출력 스캔 생략) | 강제 `BYPASS` | `query + documents` 입력 토큰만 선차감·정산 (`completion_tokens = 0`) |
| **Speech-to-Text** (`audio_transcription`, `[audio]`) | `whisper-tiny` ~ `whisper-large-v3-turbo` | `/v1/audio/transcriptions` (`vllm-rbln[audio]`, `transformers`) | 선택적 `prompt` 입력 스캔 + 전사 결과 텍스트 출력 스캔(단건) | 강제 `BYPASS` | 오디오 길이(헤더 초당 `25` 토큰 환산, 파싱 불가 시 바이트 상한 비례) 선차감 → 응답 `usage` 또는 환산값 정산 |

- **이미지 입력(`image_url`) 검증 및 SSRF 차단**:
  1. **허용 소스**: 기본은 인라인 `data:image/{png,jpeg,webp};base64,...`만 허용한다. 원격 URL은 게이트웨이 설정 `allowed_image_hosts`(내부 S3/오브젝트 스토리지 도메인 allowlist, `https` 전용)에 정확히 일치할 때만 허용하며, `gateway`가 직접 검증·다운로드하여 `data:` URI로 인라인 변환한 뒤 업스트림 `vllm-rbln`에 전달한다(`vllm-rbln` Pod의 외부 네트워크 직접 호출 및 DNS 리바인딩 차단; 해석된 IP가 루프백·사설·링크로컬·클라우드 메타데이터 `169.254.169.254` 대역이면 즉시 `400`/`403` 거절).
  2. **크기·해상도 사전 가드 (`mm_limits`)**: 업스트림 `--limit-mm-per-prompt`·`optimum_overrides.visual.max_seq_len`·`max_pixels` 한도를 넘어 엔진 오류가 나는 것을 막기 위해, 전용 실행 풀에서 이미지 개수(`max_images`), 디코딩 바이트(`max_image_bytes`), 이미지 헤더 기준 `width * height <= max_pixels`를 사전 검사하고 초과 시 `400`으로 거절한다.
  3. **이미지 토큰 추정**: 선차감 시 이미지당 `ceil((width * height) / 784)` 토큰(28×28 패치 기준 보수적 근사)을 입력 토큰에 합산하고, 응답의 `usage.prompt_tokens`로 최종 정산한다.
- **오디오 업로드 상한**: `/v1/audio/transcriptions`의 `multipart/form-data` 본문은 `max_audio_upload_bytes`(기본 `26214400`, 25 MiB) 및 허용 확장자/매직바이트(`wav`, `mp3`, `flac`, `m4a`, `ogg`, `webm`)를 스트리밍 단계에서 검사한다.
- **비텍스트 유해성 한계 명시**: 텍스트 DFA·ONNX 가드레일은 이미지 픽셀이나 오디오 파형 내부의 시각·음성 유해성을 직접 판독하지 않는다(고위험 테넌트의 시각 안전 검사는 Post-M6에서 `Llama-Guard-4-12B` 보조 판정 연동으로 확장).

### 3.10 `NopsyModel` CRD 및 `operator` 서빙 매핑 계약

- **CRD**: `apiVersion: nopsy.ai/v1alpha1`, `kind: NopsyModel`(Namespaced). 한 CR은 실제 모델 하나(`servedModelName`)를 선언하고, `operator`는 CR마다 하위 리소스를 `ownerReferences`로 묶어 생성한다. 하위 Pod에는 `nopsy.ai/model=<servedModelName>`, `nopsy.ai/role=agg|prefill|decode` 라벨을 붙이고, `telemetry`는 이 라벨로 `NpuEndpointHealthSnapshot.model_name`·`serving_role`을 채운다(§3.5).

```yaml
apiVersion: nopsy.ai/v1alpha1
kind: NopsyModel
metadata:
  name: exaone-3-5-32b
  namespace: nopsy-serving
spec:
  servedModelName: exaone-3.5-32b
  source: { hfId: LGAI-EXAONE/EXAONE-3.5-32B-Instruct, revision: <commit-sha> }
  task: chat                    # chat | embedding | rerank | audio_transcription
  modalities: [text]
  image: repo.rebellions.ai/rebellions/rbln-serve:0.12.1
  npu:
    product: RBLN-CA25          # RBLN-CA22 | RBLN-CA25 | RBLN-CR13
    devicesPerReplica: 8        # ATOM: 칩 수, Rebel100: 카드 수
    samePcieRoot: true
  replicas: 2
  engine:
    modelImpl: transformers     # transformers | vllm (auto 금지)
    maxModelLen: 32768
    blockSize: 16384
    maxNumBatchedTokens: 512
    maxNumSeqs: 4
    parallelism: { tensor: 1, pipeline: 1, data: 1 }   # Rebel100 + vllm 전용
    kvCache:
      dtype: auto               # auto | fp8 (Rebel100 + vllm + blockSize < maxModelLen 전용)
      prefixCaching: true
      subBlockSize: 512         # 생략 시 maxNumBatchedTokens; state-space 모델은 prefixMatchUnit 사용
      gpuMemoryUtilization: 0.8 # RDS 사용 시 Chiplet 0 메모리 여유 확보
      offload:                  # Rebel100 + vllm 전용 (lmcache-rbln)
        tier: none              # none | cpu | rds
        cpuMaxGb: 10
        rdsMaxChunks: 1000
        rdsBufferSizeMb: 2048
    extraArgs: []
  compileCache: { storageClassName: <rwx-class>, size: 200Gi }
status:
  phase: Pending                # Pending | Invalid | WarmingUp | Ready | Degraded
  readyReplicas: 0
  observedSpecHash: <sha256>
  conditions: []
```

- **NPU 제품별 매핑·검증 규칙** (위반 시 `phase: Invalid`, 하위 리소스 미생성):

| 제품 | 허용 `modelImpl` | 장치 수 인자 | 병렬화 |
|------|------------------|--------------|--------|
| `RBLN-CA22`, `RBLN-CA25` (ATOM) | `transformers`만 | `--rbln-num-devices-per-local-rank = devicesPerReplica`(칩 수, User-level RSD) | `parallelism` 지정 불가 |
| `RBLN-CR13` (Rebel100), `transformers` | `transformers` | `--rbln-num-devices-per-local-rank 1`(카드 내 칩렛 4개는 Internal RSD로 자동 분할) | `devicesPerReplica == 1`만 허용 |
| `RBLN-CR13` (Rebel100), `vllm` | `vllm` | 장치 수 플래그 없음(`--rbln-num-devices-per-local-rank`는 `transformers` 전용. DRA/CDI가 할당한 장치를 엔진이 `RBLN_VISIBLE_DEVICES`로 고른다) | `tensor × pipeline × data == devicesPerReplica`, `pipeline > 1`과 `data > 1` 동시 금지, `pipeline > 1`이면 `maxNumSeqs >= pipeline` |

  - `task`가 `embedding`·`rerank`이면 `--runner pooling`과 `modelImpl: transformers`를 강제한다. `audio_transcription`(Whisper)도 `modelImpl: transformers`와 `vllm-rbln[audio]`가 포함된 이미지를 요구한다.
  - `RBLN-CR13`은 `modelImpl`을 생략할 수 없다(아키텍처별 지원 경로가 달라 추론하지 않는다). ATOM은 생략 시 `transformers`로 채운다.
- **KV Cache 블록·Sub-block·양자화·오프로딩 검증 규칙** (위반 시 `phase: Invalid`):
  1. **블록 크기 및 어텐션 정합성**: `blockSize`는 2의 거듭제곱이어야 하며 ATOM은 `1024..=32768`, `RBLN-CR13`은 `vllm` `512..=16384`·`transformers` `1024..=16384` 범위로 제한한다. `transformers`에서 Flash Attention(`blockSize < maxModelLen`)을 쓸 때는 `maxModelLen % blockSize == 0`을 강제하고, Pooling·Whisper 모델은 별도 지정이 없으면 `blockSize = maxModelLen`(Naive Attention)으로 설정한다.
  2. **Sub-block 약수 제약**: `prefixCaching: true`일 때 `blockSize % subBlockSize == 0`이어야 한다. `vllm`은 `subBlockSize < blockSize` 및 `subBlockSize <= maxNumBatchedTokens`, `transformers`는 `subBlockSize <= blockSize` 및 `subBlockSize >= maxNumBatchedTokens && subBlockSize % maxNumBatchedTokens == 0`을 만족해야 한다(State-space 하이브리드 모델용 `prefixMatchUnit`과 `subBlockSize`는 동시 지정 불가).
  3. **FP8 KV 제약**: `kvCache.dtype: fp8`은 `RBLN-CR13` + `modelImpl: vllm`이면서 `blockSize < maxModelLen`(Naive Attention 제외)일 때만 허용한다(`transformers`는 양자화 KV 미지원).
  4. **LMCache(`lmcache-rbln`) CPU/RDS 오프로딩**: `offload.tier: cpu | rds`는 `RBLN-CR13` + `modelImpl: vllm`에서만 허용한다(`RBLNLMCacheConnectorV1`). LMCache를 쓰는 컨테이너에는 `PYTHONHASHSEED=0`(미설정 시 connector가 `RuntimeError`)과 `LMCACHE_CHUNK_SIZE=<blockSize>`를 넣는다. `cpu` 티어는 Pod 메모리 `limits`가 `cpuMaxGb` 여유를 포함하는지 검증한다. `rds`(PCIe P2P NVMe 직결) 티어는 ① `nodeSelector`에 `rebellions.ai/rds.present: "true"` 주입, ② `LMCACHE_LOCAL_CPU=false`·`LMCACHE_STORAGE_PLUGINS=RDSBackend`·`rds_max_chunks`·`rds_buffer_size` 주입, ③ 청크당 NVMe별 Chiplet 0 메모리(`2 MiB`) 및 스테이징 버퍼 여유 확보를 위해 `gpuMemoryUtilization <= 0.85` 강제, ④ `/dev/rblnfs*` 미마운트 시 `vllm-rbln`이 무경고 Ready로 기동되는 사일런트 저하를 막기 위해 **디바이스 존재 확인 `initContainer`(`ls /dev/rblnfs*`)를 자동 주입**한다.
- **DRA 할당**: CR마다 `ResourceClaimTemplate`(`deviceClassName: npu.rebellions.ai`, `count: devicesPerReplica`, CEL `device.attributes["npu.rebellions.ai"].productName == "<product>"`)을 생성하고, `samePcieRoot: true`이면 `constraints.matchAttribute: resource.kubernetes.io/pcieRoot`를 추가한다. P/D에서 `rdma.nicsPerPod >= 2`이면 NIC 요청에 `distinctAttribute: resource.kubernetes.io/pcieRoot`를 넣어 서로 다른 물리 NIC를 고른다. Device Plugin(`rebellions.ai/npu`) 모드는 지원하지 않는다(K8s `v1.34+`, NPU Operator DRA 모드 전제).
- **자동 배치 (M7)**: `spec.placement: { mode: manual | auto, objective: throughput | latency, maxReplicas, profile{paramsB, weightDtype, kvBytesPerToken, minConcurrentSeqs}, slo{ttftP95Ms, itlP95Ms} }`(생략 시 `manual` = 현재 동작, 골든 불변). `auto`는 `npu.product`와 `placement.profile`이 필수이며 `npu.devicesPerReplica`는 자리표시값, `engine.parallelism`은 금지(플래너가 정함), `disaggregation`과는 아직 함께 쓸 수 없다. `operator`는 ① `ResourceSlice`·`ResourceClaim`으로 노드 → 카드 → 장치 재고를 만들고(읽기 전용) 내장 제품 사양표(카드당 장치 수, 장치 메모리, 지원 가중치 dtype, `allowCardSplit`; 관리자 `ConfigMap` `nopsy-placement-specs`의 `products.yaml`로 덮어쓰기)로 보완, ② 순수 함수 플래너가 `가중치 + KV(maxModelLen × minConcurrentSeqs) ≤ 장치 메모리 × 그룹 크기 × 0.9`를 만족하는 카드 정렬 후보를 목표별로 정렬, ③ 1순위를 `status.placement.selected`(제품·그룹 크기·replica·사용 카드 `sid`·노드·근거)에 기록하고 유효 spec(`devicesPerReplica`·`replicas`, CR13 `vllm`이면 `tensor`)으로 기존 렌더러에 넘긴다. 같은 spec 지문(`status.placement.specKey`)에서는 선택을 유지한다. DRA claim은 `sid in [...]` CEL로 계획한 카드만, 카드 안 그룹이면 `matchAttribute: npu.rebellions.ai/sid`로 같은 카드만 할당하고(claim 템플릿 이름에 핀 해시 접미, 라벨 `nopsy.ai/placement-instance`), Pod에는 계획 노드 `nodeAffinity`를 붙인다. Warm-up 실패 시 다음 후보(최대 3회)로 넘어가며 소진되면 `Degraded`, 후보가 없으면 `Pending`(사유 포함). 카드 식별은 `npu.rebellions.ai/sid`, 장치 메모리는 `capacity["npu.rebellions.ai"].memory`(없으면 사양표)에서 읽는다. 사양표 기준값: `RBLN-CA25`(ATOM-Max) 카드당 장치 4개·장치당 16 GiB·카드 분할 금지(공식 권고, `allowCardSplit: false` → 4의 배수 그룹만), `RBLN-CA22`·`RBLN-CR13`은 카드당 장치 1개(메모리 값은 슬라이스 `capacity` 우선). 가중치 dtype은 `fp16`·`bf16`·`int8`(W8A16, 전 제품)·`fp8`(W8A8, `RBLN-CR13`만). SR-IOV VF 분할 장치는 배치 대상이 아니다. `RBLN-CR13` + `transformers`는 1칩만 후보다. 재고 모델은 제품·노드·카드 단위이며 배치 생성 대상은 §1.1에 따라 Rebellions 제품으로 한정한다.
- **배치 검증·성적표·재배치 (M7)**: `status.placement.conditions`의 `Allocated`는 실제 `ResourceClaim` 할당이 계획(노드·카드·그룹 크기)과 다르면 `False`와 사유를 남긴다. `status.placement.report`는 서빙 Pod의 vLLM `/metrics`(API 서버 Pod 프록시)와 Warm-up 측정(`task: chat`일 때 Warm-up 스크립트가 종료 메시지로 남기는 TTFT·ITL)으로 `Pass|Warn|Unknown`을 판정하며, KV 사용률 ≥ 90%·선점 발생·SLO 초과·Warm-up 대비 ITL 2배 이상 열화는 `Warn`이다. 지표는 operator `/metrics`(`NOPSY_OPERATOR_METRICS_ADDR`, 기본 `0.0.0.0:9090`)의 `nopsy_placement_*`이다. 재배치 요청은 대상 CR 어노테이션 `nopsy.ai/placement-move: {"revision": n, "cards": [...]}`이며 리비전이 `status.placement.revision`보다 클 때만 채택한다(같은 크기의 카드 내 그룹만, 목적지는 빈 카드, replica 1개는 현재 카드와 겹치지 않아야 함). 채택하면 `moving: true`로 새 카드에 `maxSurge 1`로 먼저 띄운 뒤 옛 Pod를 내리며, spec 해시가 같으므로 Warm-up 없이 컴파일 캐시를 재사용한다. 대기 중(`Pending`)인 `auto` 모델이 같은 네임스페이스의 `auto` 모델 이동으로 풀리면 이동 계획을 지표로 보고하고, 관리자 스위치 `NOPSY_DEFRAG=on`일 때만 위 어노테이션을 써서 실행한다(기본 꺼짐, 동시 이동 1건, 최소 가용 replica 1).
- **조정(Reconcile) 순서**: `observedSpecHash`(= `SHA256(image || source || npu || engine || task)`)가 바뀌면 ① 캐시 PVC 확보(삭제 시 보존) → ② 동일 인자 Warm-up `Job`(replica 1) 실행(`phase: WarmingUp`) → ③ 성공 시 `Deployment`를 `replicas`로 롤아웃 → ④ Ready Pod가 생기면 카탈로그 `ConfigMap`에 `{name, task, modalities, model_impl, max_model_len, sub_block_size, mm_limits}`를 반영(`phase: Ready`). Warm-up 실패 시 기존 `Deployment`를 유지하고 `phase: Degraded`와 사유를 기록한다. 기동·준비 프로브는 `/v1/models`, startup 예산은 10s × 720 = 2시간, `progressDeadlineSeconds`는 7200, liveness는 `/health`다. Warm-up Job도 `/v1/models`가 응답할 때까지 기다린다.
- **P/D 분리 (M6)**: `spec.disaggregation: { prefill: {replicas, parallelism, maxNumSeqs}, decode: {...} }`는 `RBLN-CR13` + `modelImpl: vllm`에서만 허용한다. `operator`는 Rebellions 레퍼런스 디자인(llm-d `1.0.0` EPP + Gateway API Inference Extension `InferencePool`, `--kv-events-config` sub-block 이벤트 발행, `RblnNixlConnector` pull·`kv_buffer_device: "rbln"`, `VLLM_NIXL_SIDE_CHANNEL_PORT` prefill `5559`·decode `5659`, dranet RoCE NIC claim)을 따라 역할별 `Deployment`와 `InferencePool`을 렌더링하며, `offload.tier != none`일 때 LMCache는 **prefill Deployment에만** `MultiConnector`(`RBLNLMCacheConnectorV1` + `RblnNixlConnector`)로 결합하고 decode는 `RblnNixlConnector` 단독으로 설정한다. `gateway`는 P/D 모델의 `InferencePool` 진입점을 논리 엔드포인트 하나로 취급해 그 안의 Pod 선택은 llm-d에 위임하며, 해당 모델의 prefill 또는 decode Pod가 모두 `CIRCUIT_OPEN`이면 풀 전체를 `CIRCUIT_OPEN`으로 본다. 풀 진입점은 모델 카탈로그 `ModelSpec.pool_endpoint`(선택 필드)로 전달된다.

### 3.11 `admin` 관리 API 및 콘솔 인터페이스 (M8)

- **리스너·인증**: `admin_listener`(ClusterIP 전용)에서 `/api/admin/v1/*`와 콘솔 정적 파일(`/`)을 같은 출처로 서빙한다. 모든 `/api/admin/v1/*`는 `Authorization: Bearer <admin_token>`을 요구하며, 토큰은 `Secret`(`nopsy-admin-token`, 키 `token_sha256`)의 SHA-256 해시와 상수 시간 비교한다(파일 핫 리로드). 콘솔은 토큰을 `sessionStorage`에만 보관한다. API 스키마는 `admin`이 생성하는 OpenAPI(`/api/admin/v1/openapi.json`)가 정본이고 콘솔 TypeScript 타입은 여기서 생성한다.
- **조회 경로**:
  - `GET /usage?from=YYYYMMDD&to=YYYYMMDD&tenant_id=&key_id=&model=&group_by=day|key|model` — `nopsy:usage:*`(§3.2) 합산. 기간은 `TTL 35d` 안(최대 35일), 초과 시 `400`.
  - `GET /keys`, `GET /keys/{key_id}` — `VirtualKey`에서 `secret_sha256`을 뺀 필드 + `today_tokens`·`budget_used_ratio`·`inflight`(`nopsy:quota:*:inflight` `ZCARD`).
  - `GET /endpoints` — `nopsy:health:endpoint:*` 스냅샷 목록(§3.5).
  - `GET /models` — `NopsyModel` 목록의 `spec` 요약·`status`(`phase`·`conditions`·`placement`).
  - `GET /virtual-models` — `nopsy-routing`의 `virtual_models.yaml`.
  - `GET /config/gateway` — gateway 설정 파일(조회 전용, `valkey_url` 자격 증명 등 비밀 값은 `***`로 가림). `GET /placement/specs`, `GET /placement/defrag`.
- **인메모리 시계열·이벤트 모니터링 경로** (`admin` 기동 즉시 백그라운드 수집 시작, 기본 보관 `retention_secs = 1800`[30분]):
  - **링 버퍼 규약**: 지표는 `5s` 주기로 스크레이프해 직전 샘플과의 차이로 계산한 스냅샷을 고정 용량 링 버퍼(`VecDeque`, 기본 최대 `360`개 = 30분)에 적재하고 오래된 항목과 `now - retention_secs` 이전 항목을 버린다. 서킷 이벤트(`nopsy:events:circuit` Pub/Sub)도 기동 즉시 상시 구독해 단조 증가 `seq`를 붙여 별도 링 버퍼(최근 `30m` AND 최대 `500`건)에 보관한다. 각 스냅샷에는 `window_secs`·`scraped_at_unix_ms`·`partial`(일부 대상 실패)을 포함한다.
  - 스크레이프 대상 발견: `nopsy-serving` 네임스페이스 Pod 라벨(`app.kubernetes.io/name` = `nopsy-gateway`·`nopsy-telemetry`·`nopsy-operator`)의 Pod IP와 각 `metrics_listen` 포트(gateway `9090`, telemetry `9400`, operator `9090`).
  - `GET /monitoring/gateway?group_by=model|tenant_id|task&since_unix_ms=` — 버퍼 내 `scraped_at_unix_ms > since_unix_ms`(생략 시 최근 30분 전체) 시계열 배열 `series` 반환. 각 원소는 §3.8 지표에서 계산한 초당 요청, `status_class`별 비율, `nopsy_request_duration_seconds`·`nopsy_ttft_seconds`의 p50/p95(버킷 차이 보간), `cache_status` 비율, 가드레일 `action` 비율, 쿼터 거절 `reason`별 비율, 폴백 비율, `nopsy_inflight_streams`이다(레플리카 합산, 카운터 리셋 시 해당 대상의 그 구간 제외).
  - `GET /monitoring/npu?since_unix_ms=` — telemetry 지표(`rbln_npu_*` 칩별, `nopsy_endpoint_*` 엔드포인트별) 시계열 배열 반환.
  - `GET /monitoring/placement?since_unix_ms=` — operator `nopsy_placement_*` 시계열 배열 반환.
  - `GET /events/circuit` — `text/event-stream`. 연결 시 이벤트 링 버퍼의 최근 30분 이력(`Last-Event-ID` 헤더 또는 `?since_seq=` 이후분)을 `id: <seq>` 프레임으로 먼저 리플레이한 뒤 실시간 Pub/Sub 이벤트를 이어서 스트리밍한다.
- **쓰기 경로** (모든 쓰기 응답에 갱신된 대상의 `resourceVersion` 포함, 요청의 `If-Match: <resourceVersion>` 불일치 시 `409`):
  - `POST /keys` → `201 {key, token}`(`token = nopsy_<key_id>_<secret>`, 이 응답에서만 제공). `PATCH /keys/{key_id}`(한도·`allowed_models`·`guard_policy_id`·`semantic_cache_enabled`), `POST /keys/{key_id}/rotate` → 새 `token` 1회 제공, `DELETE /keys/{key_id}`. 대상은 키 `Secret`의 `keys.yaml` 전체 재작성.
  - `PUT /virtual-models` — `virtual_models.yaml` 전체 교체(§3.7 로드 검증 통과 시에만).
  - `POST /models`, `PUT /models/{name}`, `DELETE /models/{name}` — `NopsyModel` CR(§3.10 검증 통과 시에만). `DELETE`와 `replicas: 0`은 본문 `{"confirm": "<name>"}` 필수.
  - `POST /models/{name}/move` `{"cards": ["<sid>", ...]}` — `nopsy.ai/placement-move` 어노테이션을 `revision = status.placement.revision + 1`로 쓴다(채택 여부는 operator가 판정, §3.10).
  - `PUT /placement/specs` — `nopsy-placement-specs`의 `products.yaml`(operator 사양표 파서 통과 시에만). `PUT /placement/defrag` `{"enabled", "maxMoves", "minAvailable"}` — 같은 `ConfigMap`의 `defrag.yaml`. operator는 `defrag.yaml`이 있으면 환경변수 `NOPSY_DEFRAG*`보다 우선한다.
  - `GET /profiles`, `POST /profiles`, `GET /profiles/{name}`, `DELETE /profiles/{name}` — `NopsyProfile`(§3.12). 역할 replica가 1이면 `confirm`이 모델 CR 이름과 같아야 한다.
  - `POST /profiles/{name}/warmup` — Ready 이후 측정과 다른 대표 요청 4회. 끝나면 어노테이션 `nopsy.ai/profile-warmup`을 쓴다.
  - `POST /profiles/{name}/capture` — 워밍업이 끝난 Ready 세션에서 `/start_profile` → 본문의 태스크 요청 1회 → `/stop_profile`. 응답에 측정 결과를 넣는다.
  - `GET /profiles/{name}/files`, `GET /profiles/{name}/files/{file}` — `stop` 이후 rank별 `.pb` 목록과 스트리밍. 파일 이름은 `*.pb`만 허용한다.
- **오류 형식**: `{"error": {"code": "<validation_failed|conflict|not_found|unauthorized>", "message": "...", "details": [...]}}`. 검증 실패 `details`는 소비자 검증 함수의 사유를 그대로 싣는다.
- **변경 감사**: 쓰기마다 NDJSON 한 줄 `{timestamp, action, target_kind, target_name, result}`을 stdout으로 남긴다(시크릿·토큰·해시 미포함).
- **RBAC (`ServiceAccount: nopsy-admin`)**: `nopsy.ai` `nopsymodels`·`nopsyprofiles` CRUD, `nopsy-routing`·`nopsy-placement-specs` `ConfigMap`과 키 `Secret`의 `get`·`update`(이름 한정 `resourceNames`), `nopsy-admin-token` `get`, 스크레이프 대상 발견용 `pods` `list`와 프로파일 Pod `get`(`nopsy-serving` 한정). 프로파일 Pod vLLM·파일 사이드카 호출은 Pod IP로 하며, 그 외 리소스 쓰기 권한은 없다(§1.10·§1.12·§1.13).

### 3.12 `NopsyProfile` 진단 세션 (M9)

```yaml
apiVersion: nopsy.ai/v1alpha1
kind: NopsyProfile
metadata:
  name: session
  annotations:
    nopsy.ai/profile-warmup: "4"    # admin이 워밍업 성공 후 기록. 없으면 capture 거절
spec:
  model: exaone-3-5-32b             # NopsyModel 이름
  role: agg                         # agg | prefill | decode
  ttlSeconds: 1800
status:
  phase: Ready                      # Pending | Preparing | Ready | Failed
  mode: spare                       # spare | drain
  pod: session-pod
  vllmPort: 8000                    # decode는 8200
  filePort: 8081
  message: null
```

- `operator`는 대상 모델이 `Ready`이고 역할이 맞을 때만 Pod를 만든다. 여유 NPU가 `devicesPerReplica` 이상이면 `spare`, 아니면 해당 역할 서빙 replica를 하나 줄이는 `drain`이다. `drain` 표시는 모델 어노테이션 `nopsy.ai/profile-drain: <role>`이며, 서빙 렌더는 그 역할 Deployment replica만 하나 줄인다. `NopsyModel.spec.replicas`는 바꾸지 않는다.
- 프로파일 Pod 라벨은 `nopsy.ai/profile=<session>`과 `nopsy.ai/role=profile`만 쓰고 `nopsy.ai/model`은 붙이지 않는다. 컴파일 캐시 PVC `<model>-compile-cache`를 마운트한다. 파일 사이드카는 `RBLN_PROFILER_DIR`를 읽기 전용으로 열고 `filePort`에서 `*.pb`만 제공한다.
- 세션 삭제·TTL 만료 시 `operator`가 Pod·claim을 지우고 drain 어노테이션을 제거한다. 모델 조정은 원래 replica로 되돌린다.

### 3.13 공유 파이프라인 crate와 Aura 홉 (계획)

계약은 §1.14. 아래는 추출 이후의 crate 경계와 `aura + nopsy` 와이어다. 코드가 들어오기 전에는 현행 `nopsy-gateway` 내부 모듈이 구현이다. 계획 crate의 내부 설계는 `crates/nopsy-guardrail/DESIGN.md`·`crates/nopsy-cache/DESIGN.md`·`crates/nopsy-route/DESIGN.md`.

| crate | 담는 구현 | feature |
|------|-----------|---------|
| `nopsy-common` | 기존 타입·trait | 없음. I/O 없음 유지 |
| `nopsy-guardrail` | 현 `guardrail/*`, `media/*` | `ml-onnx` |
| `nopsy-cache` | 현 `cache/policy`, `store`, `record`, `semantic` | 기본은 메모리+정책. `valkey`, `ml-onnx` |
| `nopsy-route` | 현 `catalog`, `endpoints`, `affinity`. 소비자는 `nopsy-gateway` | `health`: `health`, `health_router`, Valkey 스냅샷 |

추출 전에 끊는 결합: `cache/policy`의 `axum::HeaderMap`·`VirtualKey`는 `tenant_id`와 일반 헤더 맵으로 바꾼다. `media`의 `crate::error::ApiError`와 `cache/record`의 `audit::SharedAction`은 crate 자체 타입으로 바꾼다.

Aura는 저장소 `https://github.com/didim-app-team/nopsy.git`의 crate를 git 의존으로 가져오며 `rev` 또는 tag에 검증된 커밋을 핀한다. 브랜치 추적은 금지한다. Cargo git 의존은 패키지 이름으로 워크스페이스 멤버를 찾는다. 계획 crate는 첫 코드가 들어올 때 `Cargo.toml` 멤버에 넣는다. 로컬 `[patch]`는 gitignore된 `.cargo/config.toml` 또는 `cargo --config`로만 넣는다. Aura `Cargo.toml`에 `[patch]`를 커밋하지 않는다. `nopsy-gateway`는 추출 뒤 path로 다시 붙인다. 현재 저장소는 공개라 CI·이미지 빌드는 네트워크로 fetch한다. 비공개로 바뀌면 `contents: read` 토큰 또는 BuildKit secret을 쓴다. Aura `llm-gateway` 이미지 빌드는 그 git fetch를 포함한다. Aura가 소비하는 crate는 `nopsy-common`·`nopsy-guardrail`·`nopsy-cache`다.

**프로파일과 주인**

| 프로파일 | 1단 `ModelRouter` | 2단 `EndpointRouter` | 가드레일·캐시 |
|----------|-------------------|----------------------|---------------|
| `nopsy only` | Nopsy 가상 모델 | Nopsy health/static | Nopsy |
| `aura only` | Aura가 `nopsy-common` trait으로 `aura-auto`·해석된 모델을 고름 | Aura가 지금 시도하는 공급자 URL을 고름. Fallback·circuit은 Aura | Aura가 `nopsy-guardrail`·`nopsy-cache` 사용. 캐시 프로파일 `aura` |
| `aura + nopsy` | Aura가 Nopsy 모델 또는 외부 API를 고름 | Aura는 지금 시도하는 목적지 URL만. Nopsy면 Pod 선택은 Nopsy 2단 | 앞문 Aura가 캐시·Vault 왕복·ML. Nopsy 캐시는 끔. Nopsy는 검사·차단만 |

`aura only`·`aura + nopsy`의 업스트림 목적지에는 OpenAI 등 외부 API가 포함된다. `nopsy only`는 §1.1대로 `vllm-rbln`만 서빙하며 외부 API 행을 두지 않는다.

**캐시 정책 프로파일** (`nopsy-cache`)

| 프로파일 | 소비자 | 규칙 |
|----------|--------|------|
| `nopsy` | `nopsy-gateway` | §3.3. `temperature` 생략은 BYPASS. `finish_reason == "stop"`만 저장. 폴백 홉은 저장하지 않음. 네임스페이스는 요청 `model` |
| `aura` | Aura LLM Gateway | 현행 Aura exact-match 전부. `temperature` 생략도 캐시. `finish_reason == "length"`만 저장하지 않음(`tool_calls` 저장). Fallback 응답도 저장. 키에 `stream`을 넣지 않음. hit는 단건 JSON. 키의 모델은 해석된 실제 이름이라 `aura-auto`와 `X-Aura-Route-Pin`이 충돌하지 않음. L3·`ml-onnx`는 켜지 않음. 키 필드=`tenant`+해석된 모델+messages+tools/tool_choice/max_tokens/temperature |

Aura lab/CI는 메모리 L1이다. 다중 레플리카 L2는 Aura 클러스터의 Valkey이며 `nopsy-cache` feature `valkey`를 쓴다. Nopsy Valkey(쿼터·헬스)와 섞지 않는다. NATS KV는 Aura 응답 캐시 SoR로 쓰지 않는다.

**`aura + nopsy` 홉**

- Aura는 테넌트마다 Nopsy VirtualKey를 `Authorization: Bearer nopsy_vk_<id>_<secret>`로 붙인다. 매핑과 토큰은 `aura-llm-gateway`에만 마운트하는 Secret이다. 키 발급·정본은 Nopsy `keys.yaml`이다. Aura는 그 Secret을 파일 워처로 핫 리로드한다. 매핑이 없는 테넌트는 `403`이며 기본 키·공유 키는 쓰지 않는다.
- 홉 키는 `vault_roundtrip: false`, `semantic_cache_enabled: false`다. `allowed_models`는 Aura가 이 홉에 넣을 **실제 모델 이름**을 모두 담는다. 빈 목록은 거절이다(§3.7).
- Aura 1단의 Nopsy 모델 목록 정본은 그 키로 호출한 Nopsy `GET /v1/models`다. lab은 같은 이름을 `providers.json`에 고정할 수 있다.
- 요청 `model`은 Aura 1단이 고른 실제 이름이다. `aura-auto`와 Nopsy 가상 모델 이름은 넣지 않는다. Nopsy 1단은 실제 모델 이름을 그대로 받는다(§3.7).
- `POST /v1/chat/completions`와 `POST /v1/embeddings`는 같은 홉이다. Aura 앞단 가드레일·캐시, 테넌트 VirtualKey, `Cache-Control: no-store`를 둘 다 적용한다.
- Aura는 입력에서 Vault 가명화와 ML 분류를 한 뒤 보낸다. Nopsy는 시크릿·인젝션 패턴·남은 PII를 검사해 차단하고 Vault 복원·ML은 하지 않는다. Aura가 출력에서 복원해 Function에 돌려준다.
- 홉 미디어 한도는 Nopsy 모델 `mm_limits`(없으면 `DEFAULT_LIMITS`)다. Aura 단독 본문 상한 72 MiB는 홉에 적용하지 않는다.
- Aura는 `Cache-Control: no-store`를 보낸다. Nopsy는 §3.3대로 캐시를 `BYPASS`한다.
- Nopsy 2단만 NPU Pod 또는 P/D 풀을 고른다. Aura는 Nopsy Service URL만 본다.
- Nopsy가 `408`·`429`를 뺀 `4xx`(가드레일 `400`, SSRF·인가 `403`, 인증 `401`)를 주면 Aura는 외부 API로 폴백하지 않고 그대로 반환한다. 연결 실패·`5xx`·`408`·`429`만 `providers[]` 다음 후보로 넘어간다.
- 응답 캐시 적중 시 Aura는 Nopsy를 호출하지 않는다. Aura는 Nopsy 응답의 `x-nopsy-request-id`·`x-nopsy-resolved-model`·`x-nopsy-backend-pool`을 Phoenix 스팬·로그에 남긴다. `kind: nopsy` 공급자는 EngineBook `/metrics` 폴링에서 뺀다. Nopsy 공개 리스너에는 `/metrics`가 없다.

# ROADMAP.md

본 문서는 **Nopsy**의 단계별 수행 계획, TDD 검증 기준(`Step → Verify`), 그리고 추후 결정 항목을 관리한다. 시스템 계약과 인터페이스 스키마는 [ARCHITECTURE.md](ARCHITECTURE.md)를 참조한다.

---

## 1. 마일스톤 개요 및 TDD 하네스 원칙

- **TDD 사이클**: 모든 단계는 **문서(`DESIGN.md`) 작성 → 스켈레톤 및 trait 경계 정의 → 실패 테스트 작성 → 최소 구현 → 통합 검증** 순서를 엄격히 따른다.
- **이원화 테스트 하네스**:
  - **단위·컴포넌트 테스트 (`cargo test --workspace`)**: `Valkey`, `VectorStore`, `RSMD`, `Kubelet`, `ONNX`, `vllm-rbln`을 모두 인메모리 Fake/Mock 구현체로 주입해 외부 데몬 없이 단독 실행한다.
  - **통합 테스트 (`docker-compose.test.yml`)**: 실제 `Valkey` 컨테이너(및 M4에서 확정된 `VectorStore` 백엔드)를 대상으로 Lua 스크립트 원자성, 리스 만료, 벡터 필터링을 검증한다.

| 단계 | 목표 | 핵심 산출물 | 상태 |
|------|------|-------------|------|
| **M0** | 기술 조사, 설계 리뷰 반영 및 아키텍처·일정 확정 | `ARCHITECTURE.md`, `ROADMAP.md` | 완료 |
| **M1** | 워크스페이스·CI 기반 구축 + 다중 태스크 어댑터(Chat/Embed/Rerank/STT·Ollama) + Virtual Key/쿼터/메트릭 | `nopsy-common`, `nopsy-gateway`, `README.md`, CI | 완료 |
| **M2** | RSMD·Kubelet 텔레메트리 수집기 + 엔드포인트 서킷브레이커 & 라우팅 + 태스크·모달리티 인식 모델 라우팅 | `nopsy-proto`, `nopsy-telemetry`, Valkey 헬스 연동 | 완료 |
| **M3** | 2단계 스트리밍 가드레일 + 멀티모달 입력·SSRF 보안 가드 | `nopsy-gateway` 가드레일·미디어 검증 모듈 | 완료 |
| **M4** | 3계층 캐시 (`moka` L1 + `Valkey` L2 Exact[Chat·Embed] + 싱글턴 `VectorStore` L3) | `nopsy-gateway` 캐시 모듈 | 완료 |
| **M5** | `NopsyModel` CRD + `operator`(DRA claim·서빙 인자 매핑·Warm-up → 롤아웃·카탈로그 생성) + K8s 배포·E2E 검증 | `nopsy-operator`, `deploy/`, `deploy/SETUP.md`, K8s CI 확장 | 완료 |
| **M6** | Rebel100 P/D 분리 서빙 (llm-d `InferencePool` 위임) | `nopsy-operator` P/D 렌더링, `gateway` 풀 엔드포인트 연동 | 완료 (실 RoCE 1P1D 스모크 제외) |
| **M7** | 하드웨어 재고 기반 자동 배치 플래너 (카드 경계 정렬·메모리 적합·목표별 TP/replica 선택) | `nopsy-operator` 재고·사양표·플래너, `NopsyModel.spec.placement` | **완료** — 7.1~7.3 배치, 7.4 검증·성적표, 7.5 조각화 방지·재배치(실장비·실 DRA 스모크는 보류) |
| **M8** | 관리 API(backend) + 관리 콘솔(frontend): 사용량·실시간 모니터링·NPU·모델 조회, 키·가상 모델·`NopsyModel`·배치 운영 설정 편집 | `crates/nopsy-admin`, `frontend/`, `deploy/k8s/base/admin/` | 완료 |
| **M9** | RBLN Profiler 진단 세션: 격리 Pod, Profile 탭, `/start_profile`·추론·`/stop_profile`, 트레이스 다운로드 | `NopsyProfile`, `operator` 세션 조정, `admin`·`frontend` Profile | 완료 (실 NPU `.pb`·transformers 온라인 start/stop은 보류) |
| **M10** | 가드레일·캐시·2단 라우팅을 crate로 추출. Aura는 가드레일·캐시 crate와 `nopsy-common` 라우팅 trait을 쓴다 | `nopsy-guardrail`, `nopsy-cache`, `nopsy-route`, Aura 홉 계약 | 추출 완료 (Aura 소비는 Aura ROADMAP) |

---

## 2. 단계별 상세 계획 (Step → Verify)

### M1. 워크스페이스·CI 구축 + 다중 태스크·Ollama 어댑터 + Virtual Key 쿼터·메트릭
- **Step 1.1**: Cargo 워크스페이스(`crates/nopsy-common`, `crates/nopsy-gateway`), 루트 `README.md`, `DESIGN.md`, `docker-compose.test.yml`, 기본 CI(`.github/workflows/ci.yml`: `fmt`, `clippy`, `test`)를 구축하고 다중 태스크 정규화 스키마(`CanonicalRequest`: `chat`·`embedding`·`rerank`·`audio_transcription`, `ModelSpec`), 핵심 플러그인 trait(`GuardrailEngine`, `CacheStore`, `ModelRouter`, `EndpointRouter`, `KeyStore`, `QuotaLimiter`, `TokenEstimator`) 경계 및 `/v1/chat/completions`·`/v1/embeddings`·`/v1/rerank`·`/v1/audio/transcriptions`·`/v1/models` 프록시 골격을 작성한다(스트리밍 시 `stream_options.include_usage = true` 자동 주입 및 태스크-경로 불일치 `400` 검사 포함, ARCHITECTURE.md §3.1·§3.9).
  - **Verify**: CI 파이프라인 그린 확인 및 Mock `vllm-rbln` 서버 대상 Chat(단건·SSE)/Embeddings/Rerank/Audio Transcriptions/Models 통합 테스트, 잘못된 태스크 엔드포인트 호출 시 `400` 거절 테스트 통과.
- **Step 1.2**: Ollama 호환 엔드포인트(`/api/chat`, `/api/generate`, `/api/embed`, `/api/tags`) ↔ 내부 정규화 스키마 양방향 변환기(`images` base64 배열 ↔ `data:` URI `image_url` 변환 및 `/api/tags`의 `chat`·`embedding` 필터링 포함) 및 선택적 `internal_ollama_listener`(무인증 내부 바인드 포트 → 기본 키 매핑)를 구현한다.
  - **Verify**: Ollama 텍스트·이미지 요청 픽스처의 OpenAI 업스트림 변환·NDJSON 스트림 응답 테스트, `/api/tags`에서 `rerank`·`audio_transcription` 미노출 확인, 공개 리스너 무인증 차단(`401`) / 내부 리스너 기본 키 매핑 테스트 통과.
- **Step 1.3**: 선언형 `keys.yaml` 무중단 핫 리로드(`notify` + `ArcSwap`) `KeyStore`와 태스크·모달리티별 `TokenEstimator`(텍스트, 이미지 픽셀 보수적 근사, 오디오 길이 환산), `Valkey` 원자적 Lua 스크립트 기반 RPM·TPM(선차감 및 응답/스트림 종료 실사용량 정산, `embedding`·`rerank` 입력 전용 정산)·`ZSET` 리스형 `inflight` 세마포어, 정산 Lua 스크립트 내 일 단위 사용량 `Hash` 집계(`nopsy:usage:*`) 및 `daily_token_budget` 승인 거절을 구현한다(ARCHITECTURE.md §3.2·§3.9).
  - **Verify**: 키 파일 변경 시 무중단 반영 확인, RPM/TPM/동시 스트림/일 예산 한도 초과 시 `429` 반환, 비정상 스트림 중단 및 리스 TTL 만료 시 `inflight` 누수 0건, 태스크·모델·일자별 집계 정확성과 캐시 적중 시 토큰 미집계, UTC 일자 경계 분리 통합 테스트 통과.
- **Step 1.4**: `metrics_listener`와 `/metrics`에 `task` 라벨을 포함한 `gateway` Prometheus 메트릭(ARCHITECTURE.md §3.8)을 구현한다.
  - **Verify**: 태스크별 요청·토큰·쿼터 거절·가드레일·폴백 시나리오 실행 후 `/metrics` 스크랩 값 일치 단언, 공개 리스너의 `/metrics` `404` 및 `key_id` 라벨 부재 단언 테스트 통과.

### M2. RSMD·Kubelet 텔레메트리 수집기 + 엔드포인트 서킷브레이커 & 라우팅 + 모델 라우팅
- **Step 2.1**: `crates/nopsy-proto`(`rbln_services.proto` 벤더링 및 SDK 버전 명시)와 `crates/nopsy-telemetry`를 생성하고, `RSMD` gRPC 클라이언트 + Kubelet `PodResourcesLister` 디바이스 매퍼(정적 매핑 폴백 포함) + `vllm` `/metrics` 수집기 + Prometheus/OTLP 익스포터를 구현한다.
  - **Verify**: Mock `RBLNServices` 및 Mock `PodResourcesLister` 소켓 환경에서 다중 NPU 노드의 카드별 장애가 해당 카드를 할당받은 Pod(`endpoint_id`)에만 매핑되는지 검증.
- **Step 2.2**: `Valkey` 스냅샷 발행(`5s` 주기, `TTL 30s`) 및 `nopsy:events:circuit` Pub/Sub 브로드캐스트를 연결하고, `gateway`에 Staleness 감지(`15s` `DEGRADED`, `30s` `CIRCUIT_OPEN`), 상태 복구 머신, AGG `chat` 전용 `sub_block_size` 정렬 누적 멀티턴 Prefix-Affinity(`>= 64B`, 이미지 바이트 제외, `vllm_kv_cache_usage_pct >= 90%` 시 우회) 및 `embedding`·`rerank`·`audio_transcription`·짧은 프롬프트용 Least-Loaded 하이브리드 라우터를 구현한다(ARCHITECTURE.md §3.5).
  - **Verify**: 멀티턴 대화 시 동일 Pod 친화성 및 KV 포화(`>= 90%`) Pod 우회 확인, 빈 시스템 프롬프트·Pooling/STT 요청의 Least-Loaded 균등 분산 확인, 특정 Pod 소속 NPU의 `P10`·`P12`·`TDR_EVENT` 및 하트비트 단절 주입 시 해당 Pod만 감쇠·차단되고 동일 노드의 정상 Pod는 서빙을 유지하는 시나리오 테스트 통과.
- **Step 2.3**: 모델 카탈로그(`nopsy-model-catalog`)·가상 모델(`nopsy-routing`) 두 파일의 핫 리로드와 `ModelRouter`(태스크·모달리티 일치 검사, `has_images` 등 규칙 매칭, 이미지 토큰 포함 `max_model_len` 필터, `tier`/`weight` 선택, 첫 바이트 전 폴백)를 구현하고 `x-nopsy-resolved-model` 헤더·`AuditRecord.routing` 필드를 채운다(ARCHITECTURE.md §3.7).
  - **Verify**: 이종 `task` 타깃 혼입 설정 거부 테스트, 미지원 모달리티 `400` 거절 및 `has_images` VLM 자동 라우팅 테스트, 90:10 가중치 분포 통계 테스트, 1순위 모델 `CIRCUIT_OPEN`·`5xx` 주입 시 `tier: 1` 폴백 및 `4xx` 비폴백 확인, 폴백 응답 미캐시 단언 테스트 통과.

### M3. 2단계 스트리밍 가드레일 + 멀티모달·SSRF 보안 가드
- **Step 3.1**: `aho-corasick` + `regex-automata` DFA 기반 시크릿 차단(One-way), 비가시 문자 제거, 한국어·글로벌 PII 체크섬 검증 및 요청별 임시 키 `HMAC-SHA256` Vault 가명화기, 그리고 UTF-8 문자 경계(`floor_char_boundary`) 보존 SSE/NDJSON Hold-back 복원기 및 스트리밍 중 `BLOCKED` 에러 프레임 종료 처리를 구현한다(멀티모달 메시지 내 텍스트 파트, `embedding` 입력, `rerank` `query`·`documents`, `audio_transcription` 프롬프트·전사 결과 텍스트 스캔 포함).
  - **Verify**: 3바이트 한글 및 PII 토큰이 임의 청크 경계로 분할되는 퍼징(property-based) 테스트에서 UTF-8 깨짐 0건·부분 유출 0건·원문 복원 100% 확인, 태스크별 텍스트 필드 스캔 및 스트림 종료 시 Vault `zeroize` 확인.
- **Step 3.2**: Cargo `ml-onnx` feature로 분리된 유한 스레드풀 기반 INT8 양자화 프롬프트 인젝션 ONNX 분류기(`ort` + `tokenizers`, `50ms` 타임아웃 예산, `fail_closed`) 및 `task`·`input_action`/`output_action` 분리형 `AuditRecord` 로거를 구현한다.
  - **Verify**: 인젝션 픽스처 차단, 스레드풀 포화·타임아웃 시 `fail_closed` 동작, 응답 헤더(`x-nopsy-guardrail-action`)의 스트리밍/비스트리밍 시점 규칙 및 감사 로그 내 원문·시크릿·이미지 데이터 미포함 단언 테스트 통과.
- **Step 3.3**: 멀티모달 미디어 검증기를 구현한다 — `data:image/{png,jpeg,webp};base64` 디코딩 및 PNG/JPEG/WebP 헤더 해상도 파싱(`mm_limits`: `max_images`, `max_image_bytes`, `max_pixels`), `allowed_image_hosts` HTTPS allowlist 외 원격 URL 차단 및 루프백·사설·링크로컬·클라우드 메타데이터(`169.254.169.254`) IP DNS 리바인딩 차단 후 인라인 `data:` 변환, `/v1/audio/transcriptions` `multipart` 크기(`max_audio_upload_bytes`)·포맷 검증을 수행한다(ARCHITECTURE.md §1.9·§3.9).
  - **Verify**: 비허용 도메인·사설 IP·메타데이터 IP 리다이렉트/DNS 리바인딩 SSRF 차단 테스트, `max_pixels`·`max_images`·오디오 상한 초과 `400` 거절 테스트, 허용 호스트 이미지의 안전한 `data:` 인라인 변환 테스트 통과.

### M4. 3계층 캐시 (`moka` L1 + `Valkey` L2 + 싱글턴 `VectorStore` L3)
- **Step 4.1**: `task` 포함 `namespace_hash`, `chat` 샘플링 파라미터 및 텍스트 전용 `embedding`(`normalized_inputs`, `encoding_format`, `dimensions`) 정규화 키 생성기, `REDACTED`·`rerank`·`audio_transcription`·멀티모달(`image`/`audio`) 요청 강제 `BYPASS` 가드, `max_cacheable_response_bytes`·정상 완결 적재 필터, L1(`moka`)·L2(`Valkey`) Exact 캐시 및 SSE 리플레이 스트리머를 구현한다(ARCHITECTURE.md §3.3·§3.9).
  - **Verify**: 텍스트 `chat`·`embedding` Exact 적중 테스트, PII(`REDACTED`)·`rerank`·`audio_transcription`·이미지 포함 요청(VLM 및 `Qwen3-VL-Embedding`)의 캐시 미조회·미저장(`BYPASS`) 단언 테스트, 교차 테넌트·태스크 격리 테스트 통과.
- **Step 4.2**: `VectorStore` 후보 벤치마크(§3 항목 2)로 구현체를 확정한 뒤, 텍스트 전용 싱글턴 `chat` 요청에 한해 로컬 INT8 ONNX 임베딩(`ort`) + L3 시맨틱 캐시(`expires_at_unix_ms > now` 필터 및 Valkey 만료 시 비동기 stale 엔트리 정리 포함)를 연결한다.
  - **Verify**: 텍스트 싱글턴 동치 질의 `HIT_L3`, 멀티턴 대화·`embedding` 태스크 자동 L3 `BYPASS`(L1/L2만 허용), 만료된 Valkey 본문 참조 시 안전한 Miss 폴백 및 stale 엔트리 정리 통합 테스트 통과.

### M5. `NopsyModel` CRD + `operator` + Kubernetes 배포
- **Step 5.1**: `crates/nopsy-operator`와 `DESIGN.md`를 만들고 `NopsyModel` CRD 타입(`kube::CustomResource`)과 **순수 함수 렌더러**(`NopsyModel` → `ResourceClaimTemplate`·Warm-up `Job`·`Deployment`·`Service`·PVC·카탈로그 항목, KV 블록·`subBlockSize` 약수·`fp8` 제약 검증 및 `lmcache-rbln` CPU/RDS[`rebellions.ai/rds.present` 셀렉터, `gpuMemoryUtilization <= 0.85`, `/dev/rblnfs*` 확인 `initContainer`] 매핑 포함)를 구현한다(ARCHITECTURE.md §3.10).
  - **Verify**: 제품(`CA22`·`CA25`·`CR13`) × `modelImpl` × `task` × `kvCache` 조합 테이블 테스트(허용 조합의 인자·CEL 셀렉터·`pcieRoot`·LMCache/RDS `initContainer` 골든 파일 일치, 비거듭제곱 `blockSize`·`subBlockSize` 약수 위반·`transformers` `fp8`/LMCache·RDS `gpuMemoryUtilization > 0.85`·ATOM `vllm`·CR13 다중 카드 `transformers`·`pipeline`+`data` 동시 지정 거절), Warm-up `Job`과 `Deployment`의 이미지·인자 동일성 단언 통과.
- **Step 5.2**: `kube-rs` 컨트롤러로 조정 루프(`observedSpecHash` 변경 감지 → PVC → Warm-up `Job` → `Deployment` 롤아웃 → 카탈로그 `ConfigMap` 갱신, `status.phase`·`conditions` 기록)를 구현한다.
  - **Verify**: Mock API 서버(`tower-test`) 단위 테스트로 단계 순서·Warm-up 실패 시 기존 `Deployment` 유지(`Degraded`)·CR 삭제 시 PVC 보존 확인, `kind` 클러스터 통합 테스트(DRA 없이 Mock 서빙 이미지)에서 CR 적용 → `Ready` → `gateway` 카탈로그 반영 확인.
- **Step 5.3**: `deploy/k8s/base/`에 CRD·`operator`·`gateway`·`telemetry`(DaemonSet)·`Valkey` 매니페스트와 태스크별 `NopsyModel` 샘플(ATOM `transformers` LLM·VLM, CR13 `vllm` LLM, Pooling 임베딩·리랭커, Whisper)을 Kustomize로 작성하고 `deploy/SETUP.md` 런북(RCNS NPU Operator DRA 모드 전제)을 작성한다. `.github/workflows/ci.yml`에 Kustomize 검증과 컨테이너 E2E 스모크(Mock 서빙 → `gateway` → 응답) 잡을 추가한다.
  - **Verify**: `kustomize build` 및 `kubeconform` 통과, 모든 샘플 CR이 `operator` 검증 통과, 전체 워크스페이스 테스트와 E2E 스모크 통과.

### M6. Rebel100 P/D 분리 서빙 (llm-d 위임)
- **Step 6.1**: `NopsyModel.spec.disaggregation` 렌더링을 추가한다 — 역할별 `Deployment`(`--kv-events-config` sub-block 이벤트, `kv_role`·`RblnNixlConnector` pull·`kv_buffer_device: "rbln"`, LMCache 병행 시 prefill 전용 `MultiConnector` 및 decode NIXL 단독 분리), dranet RoCE NIC claim, llm-d EPP·`InferencePool`·routing sidecar(Rebellions `coding-assistant-stack` 0.12.1 구성 기준)(ARCHITECTURE.md §3.10).
  - **Verify**: ATOM·`transformers` P/D 지정 거절, prefill `maxNumSeqs >= pipeline`·prefill 전용 LMCache 결합·두 역할 동일 모델·dtype·`speculative-config` 일치 검증, 렌더링 골든 파일 테스트 통과.
- **Step 6.2**: `gateway`가 P/D 모델의 `InferencePool` 진입점을 논리 엔드포인트로 라우팅하고, `telemetry`의 `serving_role`별 상태로 풀 단위 서킷 판정을 수행한다.
  - **Verify**: prefill 또는 decode Pod 전체 `CIRCUIT_OPEN` 주입 시 풀 `CIRCUIT_OPEN` 및 `tier` 폴백, 일부만 장애 시 풀 유지 시나리오 테스트 통과. 실제 RoCE 구성 Rebel100 2노드 1P1D 스모크(수동).

### M7. 하드웨어 재고 기반 자동 배치 플래너 (완료)
목표: 사람이 `devicesPerReplica`·병렬화·`replicas`를 직접 고르는 대신, `operator`가 클러스터의 실제 가속기 구성(노드 수, 노드별 카드 종류·장수, 카드당 칩 수·메모리)과 모델 크기·목표로 배치를 고른다. 수동 지정(현재 방식)은 그대로 유지한다(ARCHITECTURE.md §1.11, §3.10).
- **Step 7.1 재고(Inventory) 수집**: DRA `ResourceSlice`(`resource.k8s.io/v1`)를 읽어 노드 → 카드 → 장치(칩) 트리를 만든다. 슬라이스에 없는 정보(카드당 장치 수, 장치당 메모리, 지원 dtype, 카드 내 묶음 규칙)는 **내장 제품 사양표**(관리자 `ConfigMap`으로 덮어쓰기 가능)로 보완한다. 재고 모델은 벤더 중립(`vendor`, `product`, `deviceClass`)으로 두되, 이번 마일스톤에서 배치를 만드는 대상은 Rebellions 제품뿐이다(GPU는 계약 §1.1 변경 후).
  - **Verify**: ATOM-Max 2노드 × 카드 4장 × 칩 4개, CR13 혼합 노드, 사양표에 없는 제품(→ 배치 대상 제외 + 경고) `ResourceSlice` 픽스처 테이블 테스트. 카드 식별 속성이 없는 슬라이스에서는 카드 경계를 추정하지 않고 "카드 정렬 불가"로 표시.
- **Step 7.2 배치 플래너(순수 함수)**: `(모델 프로파일, 목표, 재고, 사용 중 장치) → 후보 배치 목록(순위)`. 모델 프로파일은 파라미터 수·가중치 dtype(제품 사양표가 허용하는 것)·`maxModelLen`·토큰당 KV 크기. 규칙: ① ATOM RSD 그룹 크기는 `{1,2,4,…}` 중 **카드 안에서 끝나는 크기 우선**(카드당 칩 수를 넘을 때만 여러 카드, 같은 노드), ② `가중치 + 최소 KV(maxModelLen × 최소 동시 시퀀스) + 여유분 ≤ 장치 메모리 × 그룹 크기`, ③ 목표 `throughput`은 가장 작은 적합 그룹 × 최대 replica, `latency`·긴 컨텍스트는 더 큰 그룹, ④ 그룹이 카드·노드 경계를 넘지 않도록 빈 패킹.
  - **Verify**: 7B·14B·32B × fp16·int8 × 목표 테이블 테스트(예: 32B int8 → CA25 4칩 그룹, 카드당 1 replica), 메모리·재고 부족 시 사유와 함께 후보 없음, 카드 경계를 넘는 후보가 같은 크기의 카드 내 후보보다 앞서지 않음.
- **Step 7.3 CRD·조정 연동**: `spec.placement: { mode: manual | auto, objective: throughput | latency, maxReplicas }`. `auto`면 플래너 1순위로 `npu`·병렬화·`replicas`를 채워 렌더링하고 `status.placement`에 선택 근거를 기록한다. Warm-up `Job`이 메모리 부족 등으로 실패하면 다음 후보로 넘어간다(재시도 상한, 소진 시 `Degraded`). DRA claim에 카드 식별 속성 `matchAttribute`를 추가해 같은 카드 할당을 강제한다.
  - **Verify**: Mock API 서버 테스트로 `auto` → 1순위 렌더링, Warm-up 실패 → 2순위로 해시 변경·재Warm-up, 후보 소진 → `Degraded`, `manual` CR 렌더링 골든 불변.
- **Step 7.4 배치 검증·성적표**: 계획과 실제를 비교한다. ① 할당 검증: 생성된 `ResourceClaim`의 실제 할당 장치(노드·카드)가 계획 후보와 일치하는지 확인하고 불일치 시 `status.placement.conditions`에 기록한다. ② 예측 대비 실측: `telemetry`의 칩별 사용률·메모리와 vLLM 지표(KV 사용률, 대기열, TTFT·토큰 간 지연, tok/s)를 계획 시점의 예측(KV 여유·예상 동시성)과 비교해 `status.placement.report`와 메트릭(`nopsy_placement_*`)으로 남긴다. ③ 인터커넥트 영향: RSMD에 지표가 없으면 직접 측정 대신 Warm-up `Job` 끝의 짧은 부하 측정(TTFT·ITL)을 배치 후보 간 비교해 추정한다. 판정 기준은 사용률 자체가 아니라 **지연 SLO를 지키면서 `tok/s/W`가 최대**인지이며, 사용률·KV 선점(preemption) 횟수는 원인 설명용 보조 지표다.
  - **Verify**: 계획과 다른 카드가 할당된 `ResourceClaim` 픽스처 → 불일치 조건 기록, 예측과 실측 합성 지표 → 성적표 판정(통과/경고) 테이블 테스트, KV 포화·선점 급증 시 "한계 근접" 경고(사용률 100%를 정상으로 판정하지 않음).
- **Step 7.5 조각화 방지·무중단 재배치**: ① 예방: 플래너가 이미 일부 쓰이는 카드를 먼저 채우고(best-fit) 큰 그룹(4칩)이 들어갈 빈 카드를 남기는 후보에 가점한다. ② 조각모음: 큰 모델이 후보 없음으로 대기 중이고 이동으로 해소될 수 있을 때만, **새 위치에 먼저 띄워 Ready가 된 뒤 옛 Pod를 비우는(make-before-break)** 방식으로 이동 계획을 만든다(대상 CR의 `spec.placement` 변경 → 기존 Warm-up·롤아웃 경로 재사용, 컴파일 캐시 PVC 재사용). 게이트웨이는 헬스 기반 라우팅으로 이동 중에도 살아 있는 Pod로 보낸다. ③ 안전장치: 동시 이동 수 상한, 모델별 최소 가용 replica 보장, 이동용 여유 장치가 없으면 이동하지 않음, 이동 이득(배치 가능해지는 대기 모델)이 없으면 실행하지 않음, 관리자 비활성 스위치.
  - **Verify**: 1칩 모델이 카드 4장에 흩어진 재고 + 4칩 모델 대기 픽스처 → 이동 계획 생성(이동 수 최소, 최소 가용 replica 유지), 이득 없음·여유 없음·상한 초과 시 계획 없음, 예방 규칙으로 같은 요청 순서에서 흩어짐이 줄어드는지 비교 테스트, Mock API 서버로 새 위치 Ready 전에는 옛 Pod 유지.
- **하드웨어 사실(조사 결과)**: §3 항목 11.
- **구현 결과·계획 대비 차이 (2026-12)**:
  - 7.3: `auto`는 `npu.product`·`placement.profile` 필수, `disaggregation`·`engine.parallelism`과 함께 쓸 수 없다. Warm-up 실패 후속 후보는 최대 3회. `RBLN-CR13`+`transformers`는 1칩만, `vllm`은 `tensor = 그룹 크기`만 정한다. 평시 롤아웃은 기존 `maxSurge 0` 그대로(스펙 변경 Warm-up 중에도 기존 Pod가 카드를 쥐므로 재계획은 자기 장치를 빈 것으로 본다).
  - 7.4: 판정은 KV 사용률 ≥ 90%·선점·SLO 초과·Warm-up 대비 ITL 2배 열화이며 `tok/s/W`와 telemetry 칩별 사용률·메모리 연동은 하지 않았다(RSMD 전력 연동 후속, §3 항목 6). 인터커넥트 영향은 Warm-up TTFT·ITL 측정으로만 본다. 측정 스크립트는 이미지에 `curl`·`awk`가 있다고 가정한다.
  - 7.5: 예방(best-fit)은 플래너, 이동은 대상 CR 어노테이션 요청(`nopsy.ai/placement-move`). 카드 안 그룹만 이동하며 같은 네임스페이스의 `auto` 모델만 대상이다. 대기 모델이 생기면 이동 계획을 지표로 보고하고, 실제 요청은 `NOPSY_DEFRAG=on` 옵트인(기본 꺼짐).
  - 검증 범위: 재고·플래너·판정은 픽스처 테이블 테스트, 조정 루프는 가짜 API 서버, 생성한 DRA claim(CEL `sid in [...]`)은 kind 실 API 서버 admission으로 확인한다. 실제 NPU·`npu.rebellions.ai` 드라이버가 게시하는 `ResourceSlice`·할당·vLLM 지표 수집·Warm-up 측정은 실장비에서 아직 확인하지 못했다.

### M8. 관리 API(`nopsy-admin`) + 관리 콘솔(`frontend/`) (완료)
목표: 운영자가 브라우저에서 사용량·NPU·모델 상태를 보고, 키·가상 모델·`NopsyModel`을 편집한다. 별도 DB를 두지 않고 기존 선언형 정본(키 `Secret`, `nopsy-routing` `ConfigMap`, `NopsyModel` CR)과 Valkey를 읽고 쓰는 **편집기**로 만든다 — 반영은 기존 핫 리로드·조정 루프가 맡는다(ARCHITECTURE.md §1.12, §3.11).
- **결정 사항**: backend는 Rust 크레이트 `crates/nopsy-admin`(`axum`, `nopsy-common`·Valkey·`kube-rs` 재사용), frontend는 React + Vite + TypeScript SPA(정적 빌드를 `nopsy-admin` 이미지에 내장해 같은 출처로 서빙), 인증은 `Secret`의 정적 admin 토큰(단일 역할). 참고한 유사 제품: LiteLLM Admin UI(키 발급·예산·모델 관리, 일괄 작업은 확인 문구 입력 후 삭제).
- **Step 8.1 골격·인증·조회 API**: `nopsy-admin` 크레이트·`DESIGN.md`, admin 리스너(ClusterIP 전용), 정적 토큰 Bearer 인증(SHA-256 해시 상수 시간 비교, 토큰 파일 핫 리로드), OpenAPI 스키마(`utoipa`) 생성. 조회: 사용량(`nopsy:usage:*`, 테넌트·키·모델·기간 ≤ 35일 집계), 키 현황(시크릿 해시 제외 + 당일 사용량·예산 소진율·현재 `inflight`), NPU 엔드포인트(`nopsy:health:endpoint:*`), 모델(`NopsyModel` `status`·카탈로그), 가상 모델.
  - **Verify**: 토큰 없음·불일치 `401`, 응답에 `secret_sha256`·토큰 원문 부재 단언, 인메모리 Valkey Fake로 일자 경계·기간 상한 초과 `400`·모델별 합산 테이블 테스트, Mock API 서버(`tower-test`)로 CR 목록·상태 매핑 테스트.
- **Step 8.2 키 편집**: 키 발급(`key_id`·시크릿 생성, 토큰 `nopsy_<key_id>_<secret>`은 **응답에서 한 번만** 반환, 저장은 해시만)·한도/허용 모델/정책 수정·폐기(삭제)·시크릿 재발급. 키 `Secret`의 `keys.yaml`을 읽고-고치고-쓰기(`resourceVersion` 낙관적 동시성, 충돌 시 `409`)로 갱신하고 gateway는 기존 파일 워처로 반영한다.
  - **Verify**: 발급 토큰이 gateway `StaticKeyStore` 인증을 통과하는 왕복 테스트, 동시 수정 충돌 `409`, 중복 `key_id`·미등록 모델·음수 한도 `400`, 변경 감사 로그에 시크릿 부재 단언. kind 통합 테스트로 발급 → gateway 반영(Secret 볼륨 동기화 지연 포함 상한 내) 확인.
- **Step 8.3 가상 모델·`NopsyModel` 편집**: `nopsy-routing`의 `virtual_models.yaml` 편집(gateway 로드 검증과 **같은 검증 함수**로 사전 거절 — 이종 `task`·카탈로그에 없는 타깃), `NopsyModel` 생성·수정·삭제(operator `validate`와 같은 함수로 사전 검사 후 CR만 쓴다. 하위 리소스는 건드리지 않음, §1.10). 삭제와 `replicas: 0`은 확인 단계 필수(API는 `confirm` 필드 요구). 공유 검증 함수가 `nopsy-gateway`·`nopsy-operator` 의존을 끌고 오면 순수 검증부만 `nopsy-common`으로 옮긴다.
  - **Verify**: 잘못된 가상 모델·CR이 쓰기 전에 `400`(사유 포함)으로 거절, 정상 CR 쓰기 후 operator 조정 진입(Mock API 서버), admin이 `Deployment`·`Job` 등 하위 리소스에 쓰기 호출을 하지 않음 단언(RBAC도 CR·`nopsy-routing`·키 `Secret`으로 한정).
- **Step 8.4 인메모리 30분 시계열 모니터링·이벤트·운영 설정**: 외부 TSDB 없이 `admin`이 기동 시점부터 백그라운드에서 각 컴포넌트 `/metrics`를 `5s` 주기로 스크레이프(라벨 기반 Pod IP 발견: gateway `:9090`, telemetry `:9400`, operator `:9090`)하고 `nopsy:events:circuit` Pub/Sub를 상시 구독해 **고정 크기 인메모리 링 버퍼(`VecDeque`)**에 최근 `30m`(지표 기본 `360`슬롯, 서킷 이벤트 최대 `500`건 + `30m` 만료, 설정 가능)만 보관한다. 카운터·히스토그램은 직전 스크레이프와의 차이로 초당 요청·에러 비율·p50/p95 지연·TTFT·캐시 적중률·가드레일 판정·쿼터 거절·폴백을 계산하며(gateway 레플리카 합산), NPU(`rbln_npu_*`, `nopsy_endpoint_*`)·배치(`nopsy_placement_*`) 시계열과 함께 `?since_unix_ms=` 증분 조회를 지원한다. 서킷 이벤트 SSE는 접속·재연결(`Last-Event-ID`) 시 버퍼 내 최근 30분 이력을 먼저 리플레이한 뒤 실시간 이벤트를 이어 보낸다. 운영 설정: gateway 설정 조회(비밀 값 가림), 배치 사양표 `nopsy-placement-specs` 편집(operator 파서로 사전 검증), 수동 재배치(`nopsy.ai/placement-move` 어노테이션 쓰기), 조각모음 스위치(`nopsy-placement-specs`의 `defrag.yaml`을 operator가 환경변수 `NOPSY_DEFRAG*`보다 우선 읽도록 확장).
  - **Verify**: 픽스처 `/metrics` 연속 스크레이프 → 비율·분위수 계산(카운터 리셋 시 해당 구간 제외), 링 버퍼 상한(`360`개/`500`건) 및 `30m` 경과 항목 자동 퇴출·`since_unix_ms` 증분 반환 테이블 테스트, 대상 일부 실패 시 `partial: true`, Valkey Fake Pub/Sub → 버퍼 적재 후 신규 SSE 클라이언트 접속/재연결(`Last-Event-ID`) 시 이력 리플레이 + 실시간 전달 확인, gateway 설정 비밀번호 가림, 잘못된 `products.yaml`·`defrag.yaml` `400`, operator `defrag.yaml` 우선 적용 검증.
- **Step 8.5 관리 콘솔**: `frontend/`와 `DESIGN.md`. 화면: 개요(초당 요청·에러 비율·p95 지연·캐시 적중률·서킷 상태 요약 + 미니 추이), 모니터링(게이트웨이·NPU 칩별·배치 최근 30분 시계열 차트 + 서킷 이벤트 마커·실시간 피드; 진입 시 서버 30분 버퍼 전체 로드 후 `since_unix_ms` 증분 갱신), 사용량(기간·테넌트·키·모델 필터, 표·차트), 키(목록·발급·수정·폐기, 발급 토큰 1회 표시 후 재조회 불가), 가상 모델(규칙·타깃 편집, 저장 전 서버 검증 결과 표시), 모델(`NopsyModel` 상태·`placement` 성적표·재배치 요청·편집), 운영 설정(gateway 설정 조회, 사양표·조각모음 스위치 편집). API 타입은 8.1 OpenAPI에서 생성한다(수기 타입 금지). 토큰은 `sessionStorage`에만 둔다.
  - **Verify**: Vitest + Testing Library 컴포넌트 테스트(폼 검증, 서버 `400`/`409` 표시, 토큰 1회 표시, 초기 30분 시계열 렌더링 및 증분 병합, `partial` 지표 경고 표시), Playwright E2E(Mock admin API 대상 로그인 → 30분 차트 즉시 표시 → 키 발급 → 목록 반영, 삭제 확인 문구 없이는 삭제 버튼 비활성, 서킷 이벤트 수신 시 차트·NPU 화면 갱신).
- **Step 8.6 배포·CI**: `deploy/k8s/base/admin/`(Deployment[`replicas: 1`, 인메모리 버퍼 일관성]·Service·ServiceAccount·최소 RBAC·admin 토큰 `Secret`), 멀티스테이지 `Dockerfile`(frontend 빌드 → Rust 바이너리에 정적 파일 포함), CI에 frontend lint·test·build와 이미지 빌드 대상 추가, `deploy/SETUP.md` 접근 방법(`kubectl port-forward` 또는 내부 Ingress) 추가.
  - **Verify**: `kustomize build`·`kubeconform` 통과, 컨테이너 스모크(admin → Valkey 조회 → 키 발급 → gateway 인증 성공).
- **범위 밖(M8)**: 30분 초과 장기 시계열·디스크 영속 저장(TSDB 미도입 — 장기 보관은 Prometheus·Grafana를 별도로 붙인다), 다중 사용자·역할(RBAC)·SSO, `AuditRecord` 검색(외부 수집 위임), gateway 설정 편집, 테넌트별 비용·전력 귀속(§3 항목 6 RSMD 전력 연동 후), 알림.
- **구현 결과·계획 대비 차이 (2026-12)**:
  - 8.1~8.4: `crates/nopsy-admin`(`axum` + `utoipa` OpenAPI 3.1 + `kube-rs` + Valkey)을 추가하고, 순수 카탈로그 검증 함수(`validate_catalog`)를 `nopsy-common`으로 추출해 `gateway`·`admin`이 공유한다. `operator`는 `nopsy-placement-specs`의 `defrag.yaml`이 있으면 `NOPSY_DEFRAG*` 환경변수보다 우선 적용한다. 기동 시점부터 5초 주기 `/metrics` 스크레이프와 `nopsy:events:circuit` Pub/Sub를 고정 용량 인메모리 `VecDeque`(30분 `360`슬롯 / 이벤트 `500`건)에 적재하며, 카운터 리셋 구간 제외·히스토그램 선형 보간(p50/p95)·`Last-Event-ID` SSE 이력 리플레이를 검증했다.
  - 8.5~8.6: `frontend/`(React 19 + Vite + TypeScript)는 `openapi-typescript` 생성 타입만 사용해 7개 화면과 `fetch` 스트림 기반 인증 SSE 리더를 구현했다(Vitest + Testing Library 및 Playwright Chromium E2E 통과). `deploy/k8s/base/admin/`(이름 한정 최소 `Role`, `replicas: 1`), 멀티스테이지 `Dockerfile`(`frontend/dist` 내장), CI(`frontend`·`kind`·`smoke`), 컨테이너 스모크(`admin` 콘솔 서빙 → Valkey 조회 → 키 발급 → `gateway` 핫 리로드 인증)까지 검증 완료.

### M9. RBLN Profiler 진단 세션 (완료)
목표: 운영자가 Profile 탭에서 모델 하나를 골라, 평소 서빙과 분리된 짧은 세션으로 RBLN 트레이스를 받아 관리자 PC의 Perfetto에서 분석한다. `NopsyModel` 생성 폼과 평소 서빙 스펙에는 profile 필드를 두지 않는다. `RBLN_PROFILER`는 프로세스 시작 전에만 읽히고, 녹화는 `POST /start_profile`부터 `POST /stop_profile`까지만 한다. 분석 파일은 `.pb`이다(`--profiler-config` torch 병합은 Rebel100 `vllm` 전용이라 기본 경로에서 쓰지 않는다).

- **결정 사항**:
  - 세션 정본은 `NopsyProfile` CR 하나다. 클러스터에 활성 세션은 하나만 둔다. `admin`은 이 CR만 쓰고, Pod·claim·볼륨은 `operator`가 만든다.
  - 프로파일 Pod는 대상 모델과 같은 이미지·서빙 인자·컴파일 캐시 PVC·병렬화를 쓰고, `RBLN_PROFILER=1`과 `RBLN_PROFILER_DIR`(emptyDir)만 추가한다. Warm-up Job과 서빙 Deployment에는 이 환경변수를 넣지 않는다. Pod 라벨은 Service·카탈로그·InferencePool 선택자에 넣지 않는다. decode는 vLLM `8200`을 직접 호출한다.
  - 배치는 여유 NPU가 있으면 전용 claim으로 올리고(`spare`), 없으면 해당 역할 Ready replica 하나를 줄인 뒤 그 카드로 올린다(`drain`). `drain`이고 남는 replica가 없으면 그 모델 서빙이 세션 동안 멈추므로, 시작 전에 모델 이름 확인을 받는다.
  - 녹화 전 워밍업은 Profile 탭·`admin`이 담당한다. Ready 이후 측정 입력과 다른 대표 요청을 기본 4회 순차로 보내고, 모두 끝난 뒤에 `/start_profile`을 연다. 기본 모드는 그 사이 탭에서 입력한 태스크 요청 1회다. 요청은 `admin`이 프로파일 Pod로 직접 보내며 gateway·캐시를 거치지 않는다.
  - `/stop_profile`이 반환된 뒤 rank별 `.pb`를 브라우저로 스트리밍한다. `admin`은 트레이스를 디스크에 보관하지 않는다. 다운로드 뒤 또는 세션 TTL(기본 30분)·탭 종료 시 Pod와 claim을 지우고, `drain`이면 서빙 replica를 되돌린다.
  - P/D는 prefill과 decode를 한 세션에 하나씩 녹화한다. 부하가 걸린 동시 요청 녹화, Perfetto 내장 뷰어, torch chrometrace 병합은 이번 범위 밖이다.

- **Step 9.1 계약·세션 CR**: `ARCHITECTURE.md`에 진단 세션 계약과 `NopsyProfile` 스키마·단계(`Pending`/`Preparing`/`Ready`/`Failed`), `admin` 쓰기 범위, 프로파일 Pod 비공개 진입을 반영한다. CRD와 `operator` 검증(대상 모델 `Ready`, 역할, 활성 세션 1개)을 추가한다.
  - **Verify**: 잘못된 모델·역할·중복 세션이 거절되고, 정상 CR이 `Pending`으로 저장되는 단위 테스트.
- **Step 9.2 격리 Pod 렌더·조정**: `operator`가 `spare`면 전용 Pod를, `drain`이면 서빙 replica를 하나 줄인 뒤 프로파일 Pod를 올린다. 서빙 인자는 기존 `args::serve_role`을 재사용하고 프로파일 환경·볼륨·읽기 전용 파일 사이드카만 더한다. 종료·TTL·실패 시 리소스를 회수하고 `drain` replica를 복구한다.
  - **Verify**: 렌더 결과에 서빙 선택자 라벨·Warm-up 환경변수가 없고 `RBLN_PROFILER_DIR`가 사이드카와 공유됨, `spare`/`drain` 분기, 세션 삭제 후 replica 복구를 Mock API로 단언. 컴파일 캐시 PVC는 유지.
- **Step 9.3 `admin` 세션 API**: `POST /profiles`로 세션을 열고, Ready 이후 워밍업 4회, `POST /profiles/{name}/capture`(본문은 태스크별 진단 요청)로 `/start_profile` → 요청 → `/stop_profile`, `GET /profiles/{name}/files`와 파일 스트리밍, `DELETE /profiles/{name}`을 추가한다. capture는 Ready가 아니거나 워밍업이 끝나기 전이면 거절한다. 감사 로그에는 모델·역할·결과만 남기고 프롬프트와 트레이스 본문은 넣지 않는다.
  - **Verify**: Mock Pod에서 워밍업이 start보다 먼저 호출되고, 측정 요청이 한 번만 들어가며, stop 반환 전 파일 목록이 비어 있음, 다운로드가 스트리밍되고 서버 디스크에 파일이 남지 않음, 미인증 `401`.
- **Step 9.4 Profile 탭**: 모델·역할 선택, `drain`으로 서빙이 멈출 때의 확인, 세션 상태, 태스크별 기본 입력(수정 가능), 워밍업 진행, 측정 응답, 파일 목록·다운로드, 세션 종료를 둔다. API 타입은 OpenAPI에서 생성한다.
  - **Verify**: Vitest로 확인 문구 전 시작 버튼 비활성, 워밍업 완료 전 녹화 비활성, 다운로드 링크 표시. Playwright로 Mock admin 대상 세션 시작 → 입력 수정 → 녹화 → 다운로드 → 종료.
- **Step 9.5 배포·CI**: CRD, `operator`·`admin` RBAC(세션 CR, 프로파일 Pod 조회, 사이드카 파일 읽기), `deploy/SETUP.md`에 세션 절차와 Perfetto 분석 위치를 추가한다. CI는 Mock `/start_profile`·`/stop_profile`과 가짜 `.pb`로 9.3 경로를 검증한다.
  - **Verify**: `kustomize build`·`kubeconform` 통과, kind에서 세션 CR → Mock Pod Ready → capture → 파일 수신 → 세션 삭제 후 Pod 부재.

- **범위 밖(M9)**: 동시 부하를 유지한 채 짧은 구간만 녹화하는 모드, 콘솔 안 Perfetto, `--profiler-config` torch 병합, 트레이스 장기 보관, 여러 세션 동시 실행.
- **실장비 보류**: 실제 NPU에서 `.pb` 생성, ATOM `transformers` 온라인 `/start_profile`, 프로파일 준비만 했을 때의 처리량 변화는 Mock·kind 통과 후 실장비에서 확인한다(§3 항목 13).
- **구현 결과·계획 대비 차이 (2026-12)**:
  - 파일 사이드카는 rank 디렉터리 아래 `.pb`까지 상대 경로로 나열한다. `admin` 다운로드 경로도 그 상대 경로를 받는다.
  - `auto` 모델은 `status.placement.selected`의 replica·그룹 크기로 확인 문구와 spare/drain을 판정한다.
  - kind에는 NPU가 없어 프로파일 Pod Ready와 실제 `.pb` 생성은 보지 않는다. capture·파일 수신은 admin Mock과, 스케줄되지 않는 Pod의 IP를 로컬 Mock으로 고정한 admin kind 테스트로 확인한다. kubelet이 스케줄된 Pod의 `podIP`를 덮어쓰기 때문이다. operator kind는 세션 CR → Pod 생성 → 삭제 후 Pod 부재와 컴파일 캐시 PVC 보존을 본다.

### 후속. K3s 컴파일 캐시 RWX
목표: K3s에서 `<cr>-compile-cache`가 `ReadWriteMany`로 Bound 되도록 RWX StorageClass 제공 절차와 검증을 고정한다. 계약은 지금처럼 RWX PVC를 Warm-up·서빙 Pod가 읽기·쓰기로 직접 마운트하는 방식을 유지한다(ARCHITECTURE.md §1.2, §3.6). NFS 원본을 로컬 PVC로 복사한 뒤 `readOnly`로 여는 스테이징은 넣지 않는다.

- **결정 사항**:
  - `operator`는 컴파일 캐시 PVC를 항상 `ReadWriteMany`로 만들고, `compileCache.storageClassName`을 그대로 넘긴다. 생략하면 클러스터 기본 StorageClass를 쓴다.
  - K3s 1노드는 기본 `local-path`가 RWX를 거절하므로, 그 장비 디스크를 NFS로 내보내고 `csi-driver-nfs` StorageClass `rwx`를 만든다.
  - K3s 2노드 이상은 모든 노드가 같은 볼륨을 봐야 하므로 NAS를 NFS 원본으로 두고 같은 CSI·StorageClass `rwx`를 쓴다. 1노드에 NAS가 있으면 1노드도 NAS를 쓴다.
  - StorageClass `rwx`는 클러스터 기본값으로 두지 않는다(`local-path`는 다른 워크로드용으로 유지).
  - 범위 밖: RWO 폴백, Longhorn, 사전 공개 local-rwx, 가중치/캐시 볼륨 분리, `fsGroup`, 엔진 시작 타임아웃.

- **Step R.1 계약·런북**: `ARCHITECTURE.md` §3.6에 RWX StorageClass 전제를, `deploy/SETUP.md`에 1노드 로컬 NFS와 2노드 이상 NAS 절차·Bound 확인 명령을, operator `DESIGN.md`에 PVC 렌더 규칙(RWX, storageClassName 전달, `/cache` 읽기·쓰기 마운트)을 적는다.
  - **Verify**: SETUP에 1노드·2노드 이상 절차와 `kubectl get pvc` Bound 확인이 있고, ARCHITECTURE·DESIGN이 SETUP을 가리킨다.
- **Step R.2 렌더 고정**: 샘플·픽스처 PVC가 `ReadWriteMany`이고 `storageClassName`이 CR과 같으며, 생략 시 PVC에 `storageClassName`이 없음을 테스트한다. Warm-up Job·Deployment·프로파일 Pod는 같은 PVC를 `/cache`에 읽기·쓰기로 마운트한다.
  - **Verify**: `cargo test -p nopsy-operator --test render` 통과.
- **Step R.3 kind Pending 스모크**: kind에는 RWX 프로비저너가 없으므로 샘플 CR의 `<cr>-compile-cache`가 `Pending`이고 accessMode가 `ReadWriteMany`임을 확인한다.
  - **Verify**: `NOPSY_TEST_KUBE_CONTEXT=kind-nopsy-test cargo test -p nopsy-operator --test kind -- --include-ignored` 통과.

- **범위 밖**: 실제 K3s 노드 NFS export·NAS·NPU Warm-up Bound 스모크(실장비). PVC 용량 확장, 실패 Warm-up 재시도, 캐시 GC.
- **구현 결과 (2026-12)**: SETUP §1.1·ARCHITECTURE §3.6·operator DESIGN에 1노드 로컬 NFS·2노드 이상 NAS 절차를 넣었다. 렌더 테스트로 PVC `ReadWriteMany`·storageClassName 전달·`/cache` 읽기·쓰기 마운트를 고정했고, kind에서 샘플 CR의 compile-cache PVC가 `ReadWriteMany`·`Pending`임을 확인했다. 실제 K3s Bound 스모크는 SETUP §8 미검증에 남긴다.

### 후속. RBLN SDK 0.12.1 문서 정합
목표: `docs/` 및 docs.rbln.ai 0.12.1과 어긋난 서빙 인자·검증·P/D·프로브·헬스 판정을 맞춘다. 계약은 ARCHITECTURE.md §1.1·§1.6·§3.5·§3.10.

- **결정 사항**:
  - `--rbln-num-devices-per-local-rank`는 `transformers`에만 넣는다. `vllm`은 이 플래그를 넣지 않고, DRA/CDI가 할당한 장치를 엔진 기본 선택(`RBLN_VISIBLE_DEVICES`)에 맡긴다. 렌더 시점에 물리 `--device-ids`를 알 수 없다.
  - Llama-3.3-70B 샘플은 공식 레시피대로 ATOM `transformers`·칩 16개로 바꾼다. CR13 집계 `vllm` 샘플은 MiniMax-M2.7 집계 CR을 추가한다.
  - LMCache를 쓰는 Pod에는 `PYTHONHASHSEED=0`과 `LMCACHE_CHUNK_SIZE=<blockSize>`를 넣는다.
  - `audio_transcription`은 `transformers`만 허용한다.
  - `transformers`의 `subBlockSize`는 `<= blockSize`를 허용하고, `vllm`은 문서대로 `< blockSize`를 유지한다.
  - P/D NIXL 사이드 채널 기본 포트는 prefill `5559`, decode `5659`다. DP rank `+2` 오프셋은 엔진이 맡는다.
  - P/D에서 NIC가 2개 이상이면 `distinctAttribute: resource.kubernetes.io/pcieRoot`를 넣는다.
  - 기동·준비 프로브는 `/v1/models`, startup 예산은 2시간, `progressDeadlineSeconds`는 같은 값, liveness는 `/health`다. Warm-up도 `/v1/models`가 응답할 때까지 기다린다.
  - `rbln_npu_health == 1`은 공식 지표에서 BUSY를 포함하므로 서킷을 열지 않는다. `P10`은 ATOM에서만 스로틀로 보고, CR13 `P10`은 온도가 임계 이상일 때만 `DEGRADED`다.
  - 범위 밖(이전 결정 유지): 가중치/캐시 볼륨 분리, `fsGroup`, `VLLM_ENGINE_READY_TIMEOUT_S`, RSMD `rbln_smd_v1.proto` 교체, `--profiler-config` torch 병합.

- **Step D.1 계약·런북**: ARCHITECTURE §1.6·§3.5·§3.10, operator·common DESIGN, SETUP, MARKETING에 위 매핑을 반영한다.
  - **Verify**: CR13 `vllm` 장치 인자, LMCache 환경, STT `transformers`, P/D 포트·NIC distinct, 프로브 경로·2시간 예산, 헬스 판정이 문서와 같다.
- **Step D.2 검증·렌더**: `vllm` 경로에서 `--rbln-num-devices-per-local-rank` 부재, LMCache `PYTHONHASHSEED`·`LMCACHE_CHUNK_SIZE`, STT `vllm` 거절, `transformers` `subBlockSize == blockSize` 허용, P/D 포트 5559/5659, NIC 2개 distinct pcieRoot, 프로브 `/v1/models`·liveness `/health`·`progressDeadlineSeconds: 7200`을 테스트로 고정한다.
  - **Verify**: `cargo test -p nopsy-operator --lib --test render` 통과, 샘플 CR 전부 검증·렌더.
- **Step D.3 헬스**: `classify`가 `health == 1`로 차단하지 않고, ATOM `P10`은 감쇠, CR13 저온 `P10`은 정상으로 둔다.
  - **Verify**: `cargo test -p nopsy-common --lib health` 통과.

- **범위 밖**: 실제 NPU에서 `--device-ids` 생략 기동, RoCE handshake, Cold Compile 2시간 실측.
- **구현 결과 (2026-12)**: `vllm` 경로에서 `--rbln-num-devices-per-local-rank`를 빼고, LMCache에 `PYTHONHASHSEED=0`·`LMCACHE_CHUNK_SIZE`를 넣었다. STT는 `transformers`만 허용하고, `transformers` `subBlockSize == blockSize`를 허용한다. P/D 사이드 채널은 5559/5659, NIC 2개 이상이면 pcieRoot distinct, 프로브는 `/v1/models`·liveness `/health`·`progressDeadlineSeconds` 7200이다. `health==1`은 서킷을 열지 않고, CR13 저온 `P10`은 정상으로 둔다. Llama 샘플은 ATOM 레시피로 바꾸고 MiniMax 집계 CR13 `vllm` 샘플을 추가했다. `cargo fmt`·`clippy -D warnings`·`cargo test --workspace` 통과.

### M10. 공유 파이프라인 crate
목표: 가드레일·응답 캐시·2단 라우팅 구현을 `nopsy-gateway`에서 빼고, `nopsy-gateway`와 Aura LLM Gateway가 같은 crate를 쓴다. 바이너리는 둘로 남긴다. 계약은 ARCHITECTURE.md §1.7·§1.14·§3.13. Aura 쪽 소비·홉 배선은 Aura `ROADMAP.md`가 담당한다.

- **결정 사항**:
  - 공유 crate는 이 저장소에 둔다. `nopsy-common`은 타입·trait만 유지하고 I/O를 두지 않는다.
  - `nopsy-guardrail`은 현 `guardrail/*`·`media/*`와 feature `ml-onnx`다. `media`의 `reqwest` fetch는 feature `media`로 연다. `nopsy-cache`는 현 `cache/policy`·`store`·`record`·`semantic`이며 기본은 메모리+정책, feature는 `valkey`·`ml-onnx`다. `nopsy-route`는 현 `catalog`·`endpoints`·`affinity`이며 feature `health`가 `health`·`health_router`·Valkey 스냅샷을 연다. Aura는 `nopsy-route`를 소비하지 않는다.
  - 인증·쿼터·메트릭·감사 싱크·Aura `$` 예산·NPU telemetry는 공유하지 않는다.
  - 클라이언트가 처음 만나는 게이트웨이가 응답 캐시와 PII Vault 왕복을 소유한다. `aura + nopsy`에서 Nopsy 캐시는 `Cache-Control: no-store`로 끈다. Nopsy는 그 홉에서도 VirtualKey·쿼터·입력 가드레일 검사를 유지하고, 홉 키는 Vault 가명화·복원을 생략한다.
  - `nopsy-cache`는 정책 프로파일 `nopsy`와 `aura`를 둔다. Aura는 현행 exact-match 전부(`tool_calls` 저장, stream 키 제외, 해석된 모델)와 Valkey L2를 쓰고 L3는 켜지 않는다. Aura Fallback·circuit은 1단 다음 Aura가 소유하고, `408`·`429` 외 `4xx`는 폴백하지 않는다.
  - 코드 전에 `crates/nopsy-guardrail`·`nopsy-cache`·`nopsy-route` 폴더와 `DESIGN.md`를 둔다. `## Commands`는 첫 코드가 들어온 뒤에 추가한다. 첫 코드와 함께 workspace 멤버에 넣는다.

- **Step 10.1 계약·계획 문서 (완료, 2027-01)**: `ARCHITECTURE.md`에 공유 crate·프로파일·홉 계약을, 이 문서에 단계와 Verify를, `nopsy-common`·`nopsy-gateway` `DESIGN.md`에 추출 전 소유를 반영한다. `crates/nopsy-guardrail`·`nopsy-cache`·`nopsy-route` 폴더와 각 `DESIGN.md`를 둔다.
  - **Verify**: ARCHITECTURE §3.13 프로파일 주인 표가 `nopsy only`·`aura only`·`aura + nopsy`와 같고, 홉이 VirtualKey·실제 모델 이름·`Cache-Control: no-store`·Nopsy 2단 Pod 선택을 적는다. 세 crate 폴더에 `DESIGN.md`가 있고 `## Commands`는 없다.
- **Step 10.1b 홉 계약 고정 (완료, 2027-01)**: Aura 개발 검토를 반영해 Vault 소유·캐시 프로파일·Fallback과 2단·키·카탈로그·git `rev`·Valkey L2를 §1.4·§1.7·§1.14·§3.2·§3.13과 crate `DESIGN.md`에 고정한다.
  - **Verify**: §3.13이 Aura Vault 왕복, 홉 키 `vault_roundtrip: false`, 캐시 프로파일 `aura`/`nopsy`, Aura Fallback 뒤 2단 URL, `allowed_models` 실제 이름, `GET /v1/models`, git `rev` 핀, Aura Valkey L2를 적는다.
- **Step 10.1c 아키텍트 검토 반영 (완료, 2027-01)**: 캐시 프로파일 `aura`를 현행 Aura 계약 전부로 맞추고, `4xx` 비폴백, Aura의 `nopsy-route` 비소비, embeddings 홉, 매핑 없는 테넌트 `403`, 홉 ML은 Aura만, 추출 탈결합·`[patch]` 규칙을 고정한다.
  - **Verify**: §3.13 프로파일 `aura`가 `tool_calls` 저장·stream 키 제외·해석된 모델을 적고, 홉이 embeddings·`403`·`4xx` 비폴백·ML은 Aura만을 적는다. Aura 소비 crate 목록에 `nopsy-route`가 없다.
- **Step 10.2 `nopsy-guardrail` 추출 (완료, 2027-01)**: `guardrail`·`media` 구현과 테스트를 crate로 옮긴다. `media` 오류는 crate 자체 타입으로 바꾸고 `nopsy-gateway`는 path로 다시 붙인다. `ml_from_settings`는 crate 자체 설정 타입을 받고 `nopsy-gateway`의 `MlSettings`에 의존하지 않는다. `guard_stream`의 스트림 오류는 `reqwest`에 묶지 않는다. `media` fetch는 feature `media`다. `vault_roundtrip`이 `false`면 가명화·복원·ML을 생략하고 남은 PII는 차단한다. 첫 코드와 함께 workspace 멤버와 `DESIGN.md`의 `## Commands`를 추가한다.
  - **Verify**: `cargo test -p nopsy-guardrail`와 `cargo test -p nopsy-gateway` 통과. 홉 키에서 Vault 토큰이 두 번 바뀌지 않는다.
- **Step 10.3 `nopsy-cache` 추출 (완료, 2027-01)**: 정책에서 `VirtualKey`를 제거하고 `CacheSubject { tenant_id, guard_policy_id, semantic_cache_enabled }`와 `http::HeaderMap` 또는 호출자가 파싱한 `no_cache`를 쓴다. `record`의 `SharedAction`은 crate 자체 타입으로 바꾼다. `record_stream` 오류는 `reqwest`에 묶지 않는다. `CacheSettings` 기본값은 `serde_yaml` 없이 둔다. 정책 프로파일 `nopsy`·`aura`를 둔다. 첫 코드와 함께 workspace 멤버와 `DESIGN.md`의 `## Commands`를 추가한다.
  - **Verify**: `cargo test -p nopsy-cache`와 기존 cache 통합 테스트 통과. 프로파일 `nopsy`는 기존 BYPASS·`stop` 저장을 유지하고, `aura`는 `temperature` 생략 캐시·`length`만 미저장·`tool_calls` 저장·해석된 모델 키를 지킨다.
- **Step 10.4 `nopsy-route` 추출 (완료, 2027-01)**: 카탈로그·정적 엔드포인트·affinity를 옮기고, NPU 헬스는 feature `health`로 연다. 소비자는 `nopsy-gateway`다. 첫 코드와 함께 workspace 멤버와 `DESIGN.md`의 `## Commands`를 추가한다.
  - **Verify**: `cargo test -p nopsy-route`와 기존 health_routing 테스트 통과.
- **Step 10.5 `nopsy-gateway` 재배선 (완료, 2027-01)**: 핸들러는 공유 crate trait 구현만 주입한다. 기존 단위·통합 테스트의 기대값은 바꾸지 않는다.
  - **Verify**: `cargo test -p nopsy-gateway`와 workspace 테스트 통과.

- **범위 밖(M10)**: 게이트웨이 바이너리 통합, 쿼터 공유, Aura `$` 예산을 Nopsy로 옮기는 일, L3 `VectorStore` 교체.
- **Aura 소비**: JSON→`CanonicalRequest` 어댑터, git/`patch` 의존, `aura only`·`aura + nopsy` 배선은 Aura 저장소 일정이다.

---

## 3. 미결정 및 추후 확장 항목 (Open & Deferred Items)

1. **INT8 ONNX 기본 모델 벤치마크 확정 (M3·M4 착수 전)**:
   - 프롬프트 인젝션 분류기(`deberta-v3-base-prompt-injection-v2` INT8 등)와 다국어 임베딩 모델(`multilingual-e5-small` INT8 등)의 한국어 재현율 및 컨테이너 이미지/볼륨 마운트 배포 방식 확정.
2. **L3 `VectorStore` 구현체 선정 (M4.2 착수 전)**:
   - 후보: `Valkey Search`(저장소 일원화·네이티브 TTL), `pgvector`(트랜잭션·SQL 필터, Postgres 도입 시), 프로세스 내 HNSW(`usearch` 등, 외부 의존성 없음·레플리카 간 비공유), `Qdrant`(대규모 확장 검증, 별도 서비스·TTL 수동 처리).
   - 평가 기준: 한국어 싱글턴 질의 적중률, p99 조회 지연, 레플리카 간 공유 여부, TTL/정리 비용, 추가 운영 서비스 수.
   - **M4.2 잠정 결정**: 실측 벤치마크(모델·한국어 질의셋 필요)를 아직 수행하지 못해, trait(`VectorStore`) 경계 뒤에 외부 의존성이 없는 프로세스 내 평면 코사인 검색을 기본 구현으로 두었다(`max_entries` 상한·최신 우선 교체). 벤치마크 후 Valkey Search 등으로 교체할 수 있으며 그 전까지 레플리카 간 벡터는 공유되지 않는다.
3. **분류기 기반 모델 라우팅 (Post-M5)**:
   - 난이도·의도 분류기(ONNX 또는 경량 LLM, `RouteLLM`·`plano` preference routing 방식)를 `ModelRouter` 구현체로 추가할지 여부. 착수 전 평가 데이터셋, 품질 회귀 측정 방법, 가드레일과 합산한 지연 예산을 먼저 정한다.
4. **OpenAI `/v1/responses` 상태형 API 지원 (Post-M5)**:
   - 대화 상태 저장소 설계가 수반되는 `/v1/responses` 엔드포인트 지원 여부.
5. **Disaggregated Encoder, Speculative Decoding 및 시각 안전 모델 연동 (Post-M6)**:
   - `Qwen3-VL` Disaggregated Encoder(NIXL, 현재 Beta → 정식화 시 도입), EAGLE-3·suffix 등 speculative decoding 프로파일, 재컴파일 없는 `kvcache_num_blocks` 사후 조정 CLI 연동, 고위험 테넌트용 `Llama-Guard-4-12B` 멀티모달 안전 판정 연동.
6. **하이브리드 클라우드 폴백 및 전성비 벤치마크 (Post-M5)**:
   - 온프레미스 NPU 포화 시 외부 LLM Spillover 정책, `RSMD` 전력 연동 `tok/s/W` 회귀 벤치마크 도구.
7. **Admin UI·API → M8로 계획 확정 (§2 M8)**. 남은 미결정:
   - GitOps(Argo CD 등)가 키 `Secret`·`nopsy-routing`·`NopsyModel`을 함께 관리하면 admin 변경이 되돌려진다. admin을 해당 리소스의 단독 작성자로 둘지, GitOps `ignoreDifferences`로 나눌지 배포 환경 확정 시 정한다.
   - 정적 토큰 단일 역할의 한계(누가 바꿨는지 구분 불가) — 다중 운영자가 생기면 읽기 전용 `viewer` 토큰 또는 OIDC로 확장.
   - NPU 사용량의 테넌트별 비용·전력 귀속은 RSMD 전력 연동(항목 6) 후 M8 화면에 추가한다.
8. **`NopsyModel` 자동 확장 (Post-M6)**:
   - `vllm_queue_waiting` 등 `telemetry` 지표 기반 replica 자동 조정과 Cold Compile 시간을 고려한 확장 정책.
9. **RSMD 필드·DRA CDI 매핑 실장비 검증 (M2 이후, NPU 배포 시)**:
   - 벤더링 `rbln_services.proto`에 `p_state`·`rbln_npu_health`가 있는지(ARCHITECTURE.md §3.5 대체 규칙 적용 여부), DRA 모드 `PodResourcesLister`의 `dynamic_resources[].claim_resources[].cdi_devices[].name`이 RSMD `Device.uuid`/`name`과 매칭되는 형태인지, Rebel100(`RBLN-CR13`) `dev_id` 값을 실장비에서 확인한다.
10. **OTLP 직접 익스포트 보류 (M2.1)**:
   - `telemetry`는 Prometheus `/metrics`만 구현한다. OTLP는 OTel Collector의 Prometheus receiver 스크랩으로 대체하며, 직접 OTLP push가 필요해지면 추가한다.
11. **자동 배치 플래너 하드웨어 사실 확인 (M7, 2026-12 조사 완료 — docs.rbln.ai)**:
   - 카드 식별: DRA `ResourceSlice`(노드당 1개, pool = 노드 이름) 장치 속성 `npu.rebellions.ai/sid`("Card/board identifier"). CEL은 `device.attributes["npu.rebellions.ai"].sid`. 장치 메모리는 `capacity["npu.rebellions.ai"].memory`. 표준 속성 `resource.kubernetes.io/pcieRoot`·`numaNode`도 게시.
   - 카드 구성: `RBLN-CA25`는 카드당 장치 4개(카드 64 GB → 장치당 16 GB), 다른 ATOM과 `RBLN-CR13`은 카드당 장치 1개.
   - 카드 분할: 공식 권고는 "CA25 카드의 장치 4개를 같은 RSD 그룹·같은 컨테이너에 둘 것(카드를 두 워크로드로 나누지 말 것)". → 사양표 `allowCardSplit` 기본 `false`(CA25는 4·8·16칩 그룹만), 관리자가 켜야 1·2칩 그룹 허용.
   - 칩 공유: DRA 드라이버에 SR-IOV VF 장치 클래스(`npu-vf1.rebellions.ai`, `npu-vf4.rebellions.ai`, Device Config Manager로 노드 사전 분할)가 있으나 `vllm-rbln` 서빙 지원·대상 제품이 문서로 확인되지 않아 **플래너 대상에서 제외**(향후 항목).
   - 가중치 dtype: 장치 연산은 `float16`·`bfloat16`, INT8 가중치(W8A16)는 모든 RBLN NPU, W8A8(FP8)은 fp8 커널이 있는 Rebel100만.
   - 컴파일 캐시: 키는 서빙 설정(`max_model_len`·`block_size`·`max_num_seqs`·`max_num_batched_tokens`)·`num_devices_per_local_rank`·`gpu_memory_utilization`·가중치 식별자·컴파일러 major.minor·NPU 종류. `optimum_overrides.device`(장치 번호)는 제외 → **다른 카드로 옮겨도 재사용**(7.5 재배치 전제 성립).
   - 인터커넥트: RSMD에 실시간 칩·카드 간 대역폭·지연 지표는 없다(`RblnListTopology`는 NUMA·RSD 그룹·PCIe 링크 속도/폭만). `rbln-smi --topo` 거리 행렬(같은 카드 4, 다른 카드·NUMA 8)과 `rblnBandwidthLatencyTest`(CA25 P2P 약 59 GB/s, 2.24 µs)는 정적·수동 도구 → 7.4는 Warm-up 부하 측정 비교로 추정.
   - 남은 미확인: `RBLN-CR13`·`RBLN-CA22` 장치 메모리 실측값(슬라이스 `capacity`가 우선, 없으면 관리자 사양표), `sid`의 클러스터 내 유일성(보드 시리얼로 가정).
12. **한글 이름·주소 PII 탐지 보류 (M3 가드레일 확장)**:
   - 현재 PII 패턴은 ASCII 정규식뿐이라(`guardrail/patterns.rs`, DFA `unicode(false)`) 한글 문장 속 주민등록번호·전화번호·이메일·카드 등 정형 PII는 잡지만(UTF-8 경계·Hold-back 테스트 포함) **한글 이름·주소 같은 비정형 PII는 탐지·가명화하지 못한다**. ML 분류기(`guardrail_ml`)는 프롬프트 인젝션 전용이다.
   - 보류 사유: 정규식으로는 정확도가 나오지 않아 NER 계열 모델이 필요하고, 그러면 Hold-back 창(최대 일치 길이 `MAX_MATCH_LEN = 200`바이트, 유한성 계약)·스트리밍 청크 경계 처리·`fail_closed` 예산(ARCHITECTURE §1 계약 8)을 다시 설계해야 한다.
   - 착수 전 정할 것: 탐지 방식(NER 모델 vs 사전·규칙), 스트리밍 출력 경로 적용 범위, 지연 예산, 오탐 시 `REDACTED` 캐시 우회 영향, 한글 평가 데이터셋. 그때까지 한글 이름·주소가 들어갈 수 있는 워크로드에는 이 한계를 운영 문서·MARKETING에 과장 없이 명시한다.
13. **RBLN Profiler 실장비 확인 (M9 이후, NPU 배포 시)**:
   - 온라인 서빙에서 `RBLN_PROFILER=1`만으로 `/start_profile`·`/stop_profile`이 `vllm`·`transformers` 모두 `.pb`를 쓰는지, `RBLN_PROFILER_DIR`의 rank별 파일 이름, 준비만 하고 녹화하지 않을 때의 처리량 변화를 실장비에서 확인한다. 공식 온라인 예제는 `--model-impl vllm`과 `--profiler-config` 경로를 보여 주며, `transformers` 온라인 start/stop은 문서에 같은 예시가 없다.

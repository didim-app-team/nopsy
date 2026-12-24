# ROADMAP.md

본 문서는 **Nopsy**의 단계별 수행 계획, TDD 검증 기준(`Step → Verify`), 그리고 추후 결정 항목을 관리한다. 시스템 계약과 인터페이스 스키마는 [ARCHITECTURE.md](ARCHITECTURE.md)를 참조한다.

---

## 1. 마일스톤 개요 및 TDD 하네스 원칙

- **TDD 사이클**: 모든 단계는 **문서(`DESIGN.md`) 작성 → 스켈레톤 및 trait 경계 정의 → 실패 테스트 작성 → 최소 구현 → 통합 검증** 순서를 엄격히 따른다.
- **이원화 테스트 하네스**:
  - **단위·컴포넌트 테스트 (`cargo test --workspace`)**: `Valkey`, `Qdrant`, `RSMD`, `Kubelet`, `ONNX`, `vllm-rbln`을 모두 인메모리 Fake/Mock 구현체로 주입해 외부 데몬 없이 단독 실행한다.
  - **통합 테스트 (`docker-compose.test.yml`)**: 실제 `Valkey`·`Qdrant` 컨테이너를 대상으로 Lua 스크립트 원자성, 리스 만료, 벡터 필터링을 검증한다.

| 단계 | 목표 | 핵심 산출물 | 상태 |
|------|------|-------------|------|
| **M0** | 기술 조사, 설계 리뷰 반영 및 아키텍처·일정 확정 | `ARCHITECTURE.md`, `ROADMAP.md` | 완료 |
| **M1** | 워크스페이스·CI 기반 구축 + 프로토콜 어댑터 + Virtual Key/Lua 쿼터 | `nopsy-common`, `nopsy-gateway`, `README.md`, CI | 예정 |
| **M2** | RSMD·Kubelet 텔레메트리 수집기 + 엔드포인트 서킷브레이커 & 라우팅 | `nopsy-proto`, `nopsy-telemetry`, Valkey 헬스 연동 | 예정 |
| **M3** | 2단계 스트리밍 가드레일 (UTF-8 DFA Hold-back + PII Vault + INT8 ONNX) | `nopsy-gateway` 가드레일 모듈 | 예정 |
| **M4** | 3계층 캐시 (`moka` L1 + `Valkey` L2 + 싱글턴 `Qdrant` L3) | `nopsy-gateway` 캐시 모듈 | 예정 |
| **M5** | Compile Cache Registry(`BLAKE3`) + Kubernetes(RCNS) 배포 및 E2E 검증 | `nopsy-compiler-ctl`, `deploy/`, K8s CI 확장 | 예정 |

---

## 2. 단계별 상세 계획 (Step → Verify)

### M1. 워크스페이스·CI 구축 + OpenAI/Ollama 어댑터 + Virtual Key 쿼터
- **Step 1.1**: Cargo 워크스페이스(`crates/nopsy-common`, `crates/nopsy-gateway`), 루트 `README.md`, `DESIGN.md`, `docker-compose.test.yml`, 기본 CI(`.github/workflows/ci.yml`: `fmt`, `clippy`, `test`)를 구축하고 핵심 플러그인 trait(`GuardrailEngine`, `CacheStore`, `EndpointRouter`, `KeyStore`, `QuotaLimiter`, `TokenEstimator`) 경계 및 `/v1/chat/completions`·`/v1/embeddings`·`/v1/models` 프록시 골격을 작성한다(스트리밍 시 `stream_options.include_usage = true` 자동 주입 포함).
  - **Verify**: CI 파이프라인 그린 확인 및 Mock `vllm-rbln` 서버 대상 OpenAI 채팅(단건·SSE)/임베딩/모델 목록 통합 테스트 통과.
- **Step 1.2**: Ollama 호환 엔드포인트(`/api/chat`, `/api/generate`, `/api/embed`, `/api/tags`) ↔ 내부 정규화 스키마 양방향 변환기 및 선택적 `internal_ollama_listener`(무인증 내부 바인드 포트 → 기본 키 매핑)를 구현한다.
  - **Verify**: Ollama 요청 픽스처의 OpenAI 업스트림 변환·NDJSON 스트림 응답 테스트 및 공개 리스너 무인증 차단(`401`) / 내부 리스너 기본 키 매핑 테스트 통과.
- **Step 1.3**: 선언형 `keys.yaml` 무중단 핫 리로드(`notify` + `ArcSwap`) `KeyStore`와 `Valkey` 원자적 Lua 스크립트 기반 RPM·TPM(`TokenEstimator` 선차감 및 스트림 종료 실사용량 정산)·`ZSET` 리스형 `inflight` 세마포어를 구현한다.
  - **Verify**: 키 파일 변경 시 무중단 반영 확인, RPM/TPM/동시 스트림 한도 초과 시 `429` 반환, 비정상 스트림 중단 및 리스 TTL 만료 시 `inflight` 누수 0건 통합 테스트 통과.

### M2. RSMD·Kubelet 텔레메트리 수집기 + 엔드포인트 서킷브레이커 & 라우팅
- **Step 2.1**: `crates/nopsy-proto`(`rbln_services.proto` 벤더링 및 SDK 버전 명시)와 `crates/nopsy-telemetry`를 생성하고, `RSMD` gRPC 클라이언트 + Kubelet `PodResourcesLister` 디바이스 매퍼(정적 매핑 폴백 포함) + `vllm` `/metrics` 수집기 + Prometheus/OTLP 익스포터를 구현한다.
  - **Verify**: Mock `RBLNServices` 및 Mock `PodResourcesLister` 소켓 환경에서 다중 NPU 노드의 카드별 장애가 해당 카드를 할당받은 Pod(`endpoint_id`)에만 매핑되는지 검증.
- **Step 2.2**: `Valkey` 스냅샷 발행(`5s` 주기, `TTL 30s`) 및 `nopsy:events:circuit` Pub/Sub 브로드캐스트를 연결하고, `gateway`에 Staleness 감지(`15s` `DEGRADED`, `30s` `CIRCUIT_OPEN`), 상태 복구 머신, Prefix-Affinity(`>= 64B`) / Least-Loaded(`< 64B` 핫스팟 방지) 하이브리드 라우터를 구현한다.
  - **Verify**: 빈 시스템 프롬프트 요청의 균등 분산 확인, 특정 Pod 소속 NPU의 `P10`·`P12`·`TDR_EVENT` 및 하트비트 단절 주입 시 해당 Pod만 감쇠·차단되고 동일 노드의 정상 Pod는 서빙을 유지하는 시나리오 테스트 통과.

### M3. 2단계 스트리밍 가드레일 (UTF-8 DFA Hold-back + PII Vault + INT8 ONNX)
- **Step 3.1**: `aho-corasick` + `regex-automata` DFA 기반 시크릿 차단(One-way), 비가시 문자 제거, 한국어·글로벌 PII 체크섬 검증 및 요청별 임시 키 `HMAC-SHA256` Vault 가명화기, 그리고 UTF-8 문자 경계(`floor_char_boundary`) 보존 SSE/NDJSON Hold-back 복원기 및 스트리밍 중 `BLOCKED` 에러 프레임 종료 처리를 구현한다.
  - **Verify**: 3바이트 한글 및 PII 토큰이 임의 청크 경계로 분할되는 퍼징(property-based) 테스트에서 UTF-8 깨짐 0건·부분 유출 0건·원문 복원 100% 확인, 스트림 종료 시 Vault `zeroize` 확인.
- **Step 3.2**: Cargo `ml-onnx` feature로 분리된 유한 스레드풀 기반 INT8 양자화 프롬프트 인젝션 ONNX 분류기(`ort` + `tokenizers`, `50ms` 타임아웃 예산, `fail_closed`) 및 `input_action`/`output_action` 분리형 `AuditRecord` 로거를 구현한다.
  - **Verify**: 인젝션 픽스처 차단, 스레드풀 포화·타임아웃 시 `fail_closed` 동작, 응답 헤더(`x-nopsy-guardrail-action`)의 스트리밍/비스트리밍 시점 규칙 및 감사 로그 내 원문·시크릿 미포함 단언 테스트 통과.

### M4. 3계층 캐시 (`moka` L1 + `Valkey` L2 + 싱글턴 `Qdrant` L3)
- **Step 4.1**: `namespace_hash` 및 전체 샘플링 파라미터(`response_format`, `tool_choice`, `stop`, `max_tokens` 등) 정규화 키 생성기, `REDACTED` 요청 강제 `BYPASS` 가드, `max_cacheable_response_bytes`·`finish_reason == "stop"` 적재 필터, L1(`moka`)·L2(`Valkey`) Exact 캐시 및 SSE 리플레이 스트리머를 구현한다.
  - **Verify**: PII 가명화(`REDACTED`) 요청 시 캐시 미조회·미저장(`BYPASS`) 단언 테스트, 교차 테넌트 격리 테스트, 비정상 종료 스트림 미적재 테스트 통과.
- **Step 4.2**: 싱글턴 요청 전용 로컬 INT8 ONNX 임베딩(`ort`) + `Qdrant` L3 시맨틱 캐시(`expires_at_unix_ms > now` 필터 및 Valkey 만료 시 비동기 stale 포인트 정리 포함)를 연결한다.
  - **Verify**: 싱글턴 동치 질의 `HIT_L3`, 멀티턴 대화 자동 L3 `BYPASS`(L1/L2만 허용), 만료된 Valkey 본문 참조 시 안전한 Miss 폴백 및 Qdrant 포인트 정리 통합 테스트 통과.

### M5. Compile Cache Registry (`compiler-ctl`) + Kubernetes(RCNS) 배포 하네스
- **Step 5.1**: `crates/nopsy-compiler-ctl`을 생성하고 `ATOM`(`optimum`)·`Rebel100`(`vllm` `torch.compile` 옵션 포함) 대응 `CompileManifest` 해시 산출기, 오프라인 병렬 `BLAKE3` 전체 검증(`verify --full`), Pod InitContainer용 고속 검증(`verify --fast`, `< 2s`) CLI를 구현한다.
  - **Verify**: 컴파일 파라미터·버전 변경 시 해시 불일치 차단(`exit 1`) 확인 및 대용량 더미 가중치 픽스처 대상 `--fast` 모드의 지연 시간·무결성 검증 테스트 통과.
- **Step 5.2**: `ATOM`·`Rebel100` Kustomize 베이스(`deploy/k8s/base/`), 배포 런북(`deploy/SETUP.md`)을 작성하고 `.github/workflows/ci.yml`에 Kustomize 빌드·스키마 검증 및 컨테이너 E2E 스모크 잡을 추가한다.
  - **Verify**: 전체 워크스페이스 테스트, Kustomize 렌더링/스키마 검증, 엔드투엔드 파이프라인 스모크 테스트 통과.

---

## 3. 미결정 및 추후 확장 항목 (Open & Deferred Items)

1. **INT8 ONNX 기본 모델 벤치마크 확정 (M3·M4 착수 전)**:
   - 프롬프트 인젝션 분류기(`deberta-v3-base-prompt-injection-v2` INT8 등)와 다국어 임베딩 모델(`multilingual-e5-small` INT8 등)의 한국어 재현율 및 컨테이너 이미지/볼륨 마운트 배포 방식 확정.
2. **OpenAI `/v1/responses` 상태형 API 지원 (Post-M5)**:
   - 대화 상태 저장소 설계가 수반되는 `/v1/responses` 엔드포인트 지원 여부.
3. **Rebel100 고급 KV 가속 자동화 (Post-M5)**:
   - `nixl-rbln`(RoCE RDMA 기반 Disaggregated Prefill/Decode)용 Prefill·Decode 분리 라우팅 및 `lmcache-rbln`(RDS NVMe 오프로딩) 오케스트레이션.
4. **하이브리드 클라우드 폴백, 관리 콘솔 UI 및 전성비 벤치마크 (Post-M5)**:
   - 온프레미스 NPU 포화 시 외부 LLM Spillover 정책, 웹 관리 UI, `RSMD` 전력 연동 `tok/s/W` 회귀 벤치마크 도구.

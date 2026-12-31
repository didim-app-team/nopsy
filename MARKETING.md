# Nopsy

### Rebellions NPU를 위한 프로덕션 LLMOps 스택 — 게이트웨이 하나, CR 하나로 끝낸다

> NPU에서 LLM을 서빙하는 일은 모델을 띄우는 것으로 끝나지 않습니다. 인증, 쿼터, 개인정보, 캐시, 하드웨어 장애, 첫 컴파일 대기 시간, 카드 배치와 운영 가시성까지 챙겨야 합니다.
> **Nopsy**는 이 모두를 하나의 선언형 스택으로 해결합니다.

---

## 이런 문제를 풉니다

| 현장의 고민 | Nopsy의 답 |
|---|---|
| NPU Pod 하나가 죽어가는데 트래픽이 계속 들어간다 | Pod 단위 하드웨어 서킷브레이커. 문제 카드를 가진 Pod만 자동으로 빠진다 |
| 새 모델을 올릴 때마다 Cold Compile로 수십 분씩 기다린다 | Warm-up Job이 컴파일 캐시를 먼저 채운 뒤에만 롤아웃한다 |
| 사내 LLM에 주민번호·전화번호가 새어 나갈까 걱정된다 | 스트리밍 도중에도 새지 않는 가드레일과 정형 PII 가명화 |
| 팀마다 쓰는 API와 클라이언트 SDK가 제각각이다 | OpenAI·Cohere Rerank·Ollama 호환 엔드포인트 하나 |
| 모델 설정이 틀리면 배포 후에야 알게 된다 | NPU·엔진·병렬화 조합을 배포 전에 검증하고 사유를 `status`에 기록 |
| 대형 MoE 모델을 P/D 분리로 돌리고 싶은데 설정이 너무 복잡하다 | `spec.disaggregation` 블록 하나로 prefill·decode·RoCE·라우터까지 렌더링 |
| 어떤 카드에 몇 칩으로 배치할지 매번 계산하기 어렵다 | `spec.placement.mode: auto` 재고 기반 자동 배치 플래너와 배치 성적표 |
| 키 발급·사용량·실시간 지표를 보려고 별도 DB와 대시보드를 또 깔아야 한다 | 별도 DB·외부 TSDB 없이 K8s 정본과 최근 30분 인메모리 시계열을 보여 주는 내장 관리 콘솔 |

---

## 한눈에 보는 구성

```
 클라이언트 (OpenAI / Cohere / Ollama 호환)          운영자 브라우저 (ClusterIP 내부망)
        │                                                    │
        ▼                                                    ▼
 ┌─────────────────────────────────────────────┐    ┌────────────────────────────┐
 │  nopsy-gateway                              │    │  nopsy-admin + frontend    │
 │  인증·쿼터 → 가드레일 → 3계층 캐시           │    │  30m 시계열·서킷 SSE       │
 │  → 모델 라우팅(폴백) → 엔드포인트 라우팅       │    │  키·가상모델·NopsyModel 편집│
 └───────────────┬─────────────────────────────┘    └─────────────┬──────────────┘
                 │  헬스·사용량(Valkey) / 선언형 정본(K8s Secret·ConfigMap·CRD)
 ┌───────────────┴──────────┐      ┌──────────────────────────────┴─────────────┐
 │  nopsy-telemetry         │      │  nopsy-operator                            │
 │  RSMD + Kubelet          │      │  NopsyModel CR · 자동 배치 플래너           │
 │  → Pod별 NPU 상태 판정    │      │  → DRA·Warm-up·Deployment·모델 카탈로그    │
 └───────────────┬──────────┘      └──────────────┬─────────────────────────────┘
                 │                                ▼
                 ▼                         vllm-rbln Pod (ATOM / Rebel100)
          호스트 NPU / RSMD
```

---

## 1. Gateway — 모든 요청이 지나가는 단 하나의 문

**하나의 주소, 모든 태스크.** `chat`, `embeddings`, `rerank`, `audio/transcriptions`를 같은 게이트웨이에서 받습니다. 이미지가 들어간 VLM 요청과 멀티모달 임베딩도 처리하며, Ollama 클라이언트(`/api/chat`, `/api/generate`, `/api/embed`)도 그대로 붙습니다. 스트리밍(SSE·NDJSON)은 물론 토큰 정산을 위한 `stream_options` 주입까지 알아서 합니다.

**팀·테넌트 단위 통제.** Virtual Key마다 허용 모델, RPM·TPM, 동시 요청 수, 일 예산을 걸 수 있습니다. 쿼터는 Valkey Lua 스크립트로 원자적으로 검사하고, 잘못된 요청은 쿼터를 소모하지 않습니다. 쿼터 저장소가 장애면 요청을 통과시키지 않습니다(fail-closed). 모든 호출은 테넌트·모델별 Prometheus 메트릭으로 집계됩니다.

**스트리밍에서도 새지 않는 가드레일.**
- 청크 경계에 걸친 민감 문자열까지 막는 DFA Hold-back 버퍼링으로, 글자가 잘려 나가도 부분 유출이 없습니다.
- 주민등록번호·전화번호·이메일·카드번호 등 정형 PII는 요청 단위 임시 키의 HMAC Vault로 가명화해 모델에는 원문을 보내지 않고, 응답 스트림에서만 복원합니다(한글 이름·주소 등 비정형 PII 탐지는 NER 연동 전까지 범위 밖이며 [ROADMAP.md](ROADMAP.md) §3 항목 12에 명시돼 있습니다).
- 가드레일이 한 번이라도 개입한 요청·응답은 **모든 캐시를 강제로 우회**합니다.
- 감사 로그에는 프롬프트·응답 원문과 API 시크릿을 **절대** 남기지 않습니다.
- 이미지 입력은 SSRF를 막기 위해 `data:` URI와 허용 호스트만 통과시키고, 사설망·메타데이터 IP 대역은 차단합니다.

**똑똑한 3계층 캐시.** L1(메모리) → L2(Valkey Exact) → L3(시맨틱) 순으로 조회하되, 모든 계층을 테넌트·모델·시스템 프롬프트·툴 스키마·가드레일 정책 버전 단위로 격리합니다. 텍스트 단건 chat만 시맨틱 캐시를 쓰고, 이미지·오디오·rerank는 아예 캐시하지 않으며, 정상 종료하지 않은 스트림은 저장하지 않습니다.

**두 단계 라우팅.**
1. *모델 선택*: 가상 모델(`auto` 등)과 규칙, 폴백 체인으로 실제 모델을 정합니다. 응답 첫 바이트 전에만 폴백하고, 해당 모델의 엔드포인트가 모두 막혀 있으면 호출 없이 다음 티어로 넘어갑니다.
2. *엔드포인트 선택*: 대화 앞부분 해시로 같은 대화를 같은 Pod에 붙여 KV 캐시 적중을 높이고, 한 Pod에 쏠리지 않도록 부하 상한(Bounded-Load)을 둡니다. KV 사용률이 90% 이상인 Pod는 피하고, 건강한 Pod가 있으면 `DEGRADED` Pod는 쓰지 않습니다.

---

## 2. Telemetry — NPU 한 장의 이상도 놓치지 않는다

노드마다 RSMD gRPC와 Kubelet PodResources를 결합해 **어느 Pod가 어느 카드를 쓰는지**까지 추적하고, 판정은 **서빙 엔드포인트(Pod) 단위**로 합니다. 같은 노드의 다른 Pod는 영향을 받지 않습니다.

- 열 스로틀링(`P6`, ATOM `P10`, CR13은 고온 `P10`)이나 하트비트 지연 → 가중치 감쇠(`DEGRADED`)
- 시스템 Abort·Hang(`P12`), 장치 fault, `TDR_EVENT`·`CP_EVENT`·`RSD_HARD_RESET`, 하트비트 만료 → 즉시 차단(`CIRCUIT_OPEN`)
- 모든 카드가 정상 상태로 **연속 복구된 뒤에만** 트래픽 재개
- 긴급 이벤트는 Valkey Pub/Sub로 즉시 방송되어 다음 스냅샷을 기다리지 않고 차단됩니다

---

## 3. Operator — 모델과 배치는 YAML 한 장으로 선언한다

```yaml
apiVersion: nopsy.ai/v1alpha1
kind: NopsyModel
metadata: { name: exaone-3-5-32b }
spec:
  servedModelName: exaone-3.5-32b
  source: { hfId: LGAI-EXAONE/EXAONE-3.5-32B-Instruct, revision: 0123… }
  task: chat
  npu: { product: RBLN-CA25, devicesPerReplica: 8 }
  replicas: 2
  engine: { modelImpl: transformers, maxModelLen: 32768, blockSize: 16384, … }
  compileCache: { storageClassName: rwx, size: 200Gi }
```

- **DRA `ResourceClaimTemplate` + Warm-up Job → Deployment**: 같은 이미지·같은 인자로 컴파일 캐시를 먼저 채우고, 성공해야만 롤아웃합니다. Warm-up이 실패해도 **기존 서빙은 건드리지 않고** `Degraded`로 알립니다.
- **재고 기반 자동 배치 (M7)**: `spec.placement.mode: auto`를 켜면 DRA `ResourceSlice` 카드 재고와 모델 프로파일을 계산해 카드 경계를 넘지 않는 최적 그룹 크기·카드를 고정하고, 할당 일치 여부와 실측 성적표(`Pass`/`Warn`)를 `status.placement`에 기록합니다. 큰 모델 대기 시 새 카드에 먼저 띄운 뒤 기존 Pod를 비우는 무중단 조각모음(make-before-break) 계획도 지원합니다.
- **대형 MoE를 위한 P/D 분리 (Rebel100, M6)**: `spec.disaggregation` 하나로 prefill·decode 두 역할의 Deployment, RoCE NIC claim, KV 전송(NIXL), llm-d EPP·`InferencePool`·Gateway까지 렌더링합니다.

---

## 4. Admin Console — 별도 DB 없이 바로 열리는 운영 콘솔 (M8)

`nopsy-admin` 이미지 하나에 Rust 관리 API와 React 콘솔이 함께 들어 있습니다.

- **단일 정본 유지**: 별도 데이터베이스를 두지 않고 기존 K8s `Secret`·`ConfigMap`·`NopsyModel` CR만 읽고 씁니다(`resourceVersion` 낙관적 동시성 제어). 가상 모델과 CR 저장 전에는 `gateway`·`operator`와 **동일한 검증 함수**로 사전 검사해 잘못된 설정을 즉시 거절합니다.
- **외부 TSDB 없는 최근 30분 시계열 모니터링**: `admin`이 기동 시점부터 5초 주기로 `gateway`·`telemetry`·`operator`의 `/metrics`를 스크레이프하고 서킷 Pub/Sub를 상시 구독해 인메모리 링 버퍼에 보관합니다. 브라우저를 여는 즉시 최근 30분 추이(RPS, 에러율, p50/p95 지연, 캐시 적중률, NPU 칩 상태, 배치 현황)와 실시간 서킷 이벤트 SSE 피드를 확인할 수 있습니다.
- **안전한 키·모델 수명주기 관리**: 발급·재발급된 평문 토큰은 응답 모달에서 **단 한 번만** 표시되고 서버에는 해시만 저장됩니다. 모델 삭제와 `replicas: 0` 축소는 모델명을 직접 입력해야 활성화됩니다.

---

## 시작하기

```bash
cargo test --workspace            # 외부 데몬 없이 단위·Mock 통합 테스트
deploy/smoke/smoke.sh             # Mock 서빙·K8s → gateway·admin 컨테이너 → 사용량 조회·키 발급·인증 (Docker 필요)
kubectl apply -k overlays/prod    # operator·gateway·telemetry·admin·Valkey 설치
kubectl apply -f deploy/k8s/base/samples/exaone-3-5-32b.yaml
```

계약과 설계는 [ARCHITECTURE.md](ARCHITECTURE.md), 일정과 검증 기준은 [ROADMAP.md](ROADMAP.md), 설치 런북은 [deploy/SETUP.md](deploy/SETUP.md)에 있습니다.

---

## 현재 상태 (솔직하게)

| 영역 | 상태 |
|---|---|
| Gateway · Telemetry · Operator · 자동 배치 · Admin API & 콘솔 · 배포 매니페스트 · CI (M1~M8) | 구현 완료, 자동 테스트(단위·Valkey·`kind`·Playwright·컨테이너 스모크) 통과 |
| 실제 NPU 노드 배포, DRA·RSMD 실장비 동작 및 자동 배치 실측 | **아직 검증 전** (Mock·`kind`로 검증) |
| Rebel100 P/D의 RoCE KV 전송, llm-d EPP 플래그·이미지 | **아직 검증 전** (Rebellions 참조 설계 기반) |
| ONNX 가드레일·L3 시맨틱 캐시의 실모델 벤치마크, 한글 비정형 PII(이름·주소) 탐지 | 모델 파일·NER 설계 확정 후 검증 예정 |

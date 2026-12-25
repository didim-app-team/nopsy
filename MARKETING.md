# Nopsy

### Rebellions NPU를 위한 프로덕션 LLMOps 스택 — 게이트웨이 하나, CR 하나로 끝낸다

> NPU에서 LLM을 서빙하는 일은 모델을 띄우는 것으로 끝나지 않습니다. 인증, 쿼터, 개인정보, 캐시, 하드웨어 장애, 첫 컴파일 대기 시간까지 챙겨야 합니다.
> **Nopsy**는 이 모두를 Rust로 만든 하나의 스택으로 해결합니다.

---

## 이런 문제를 풉니다

| 현장의 고민 | Nopsy의 답 |
|---|---|
| NPU Pod 하나가 죽어가는데 트래픽이 계속 들어간다 | Pod 단위 하드웨어 서킷브레이커. 문제 카드를 가진 Pod만 자동으로 빠진다 |
| 새 모델을 올릴 때마다 Cold Compile로 수십 분씩 기다린다 | Warm-up Job이 컴파일 캐시를 먼저 채운 뒤에만 롤아웃한다 |
| 사내 LLM에 주민번호·전화번호가 새어 나갈까 걱정된다 | 스트리밍 도중에도 새지 않는 가드레일과 PII 가명화 |
| 팀마다 쓰는 API와 클라이언트 SDK가 제각각이다 | OpenAI·Cohere Rerank·Ollama 호환 엔드포인트 하나 |
| 모델 설정이 틀리면 배포 후에야 알게 된다 | NPU·엔진·병렬화 조합을 배포 전에 검증하고 사유를 `status`에 기록 |
| 대형 MoE 모델을 P/D 분리로 돌리고 싶은데 설정이 너무 복잡하다 | `spec.disaggregation` 블록 하나로 prefill·decode·RoCE·라우터까지 렌더링 |

---

## 한눈에 보는 구성

```
 클라이언트 (OpenAI / Cohere / Ollama 호환)
        │
        ▼
 ┌─────────────────────────────────────────────┐
 │  nopsy-gateway                               │
 │  인증·쿼터 → 가드레일 → 3계층 캐시            │
 │  → 모델 라우팅(폴백) → 엔드포인트 라우팅        │
 └───────────────┬─────────────────────────────┘
                 │  헬스 스냅샷(Valkey)
 ┌───────────────┴──────────┐      ┌────────────────────────────┐
 │  nopsy-telemetry         │      │  nopsy-operator            │
 │  RSMD + Kubelet          │      │  NopsyModel CR             │
 │  → Pod별 NPU 상태 판정    │      │  → DRA·Warm-up·Deployment  │
 └───────────────┬──────────┘      │  → 모델 카탈로그            │
                 │                  └──────────────┬─────────────┘
                 ▼                                 ▼
          vllm-rbln Pod (ATOM / Rebel100)  ◀── 선언한 대로 생성·관리
```

---

## 1. Gateway — 모든 요청이 지나가는 단 하나의 문

**하나의 주소, 모든 태스크.** `chat`, `embeddings`, `rerank`, `audio/transcriptions`를 같은 게이트웨이에서 받습니다. 이미지가 들어간 VLM 요청과 멀티모달 임베딩도 처리하며, Ollama 클라이언트(`/api/chat`, `/api/generate`, `/api/embed`)도 그대로 붙습니다. 스트리밍(SSE·NDJSON)은 물론 토큰 정산을 위한 `stream_options` 주입까지 알아서 합니다.

**팀·테넌트 단위 통제.** Virtual Key마다 허용 모델, RPM·TPM, 동시 요청 수, 일 예산을 걸 수 있습니다. 쿼터는 Valkey Lua 스크립트로 원자적으로 검사하고, 잘못된 요청은 쿼터를 소모하지 않습니다. 쿼터 저장소가 장애면 요청을 통과시키지 않습니다(fail-closed). 모든 호출은 테넌트·모델별 Prometheus 메트릭으로 집계됩니다.

**스트리밍에서도 새지 않는 가드레일.**
- 청크 경계에 걸친 민감 문자열까지 막는 DFA Hold-back 버퍼링으로, 글자가 잘려 나가도 부분 유출이 없습니다.
- PII는 요청 단위 임시 키의 HMAC Vault로 가명화해 모델에는 원문을 보내지 않고, 응답 스트림에서만 복원합니다.
- 가드레일이 한 번이라도 개입한 요청·응답은 **모든 캐시를 강제로 우회**합니다.
- 감사 로그에는 프롬프트·응답 원문과 API 시크릿을 **절대** 남기지 않습니다.
- 이미지 입력은 SSRF를 막기 위해 `data:` URI와 허용 호스트만 통과시키고, 사설망·메타데이터 IP 대역은 차단합니다.

**똑똑한 3계층 캐시.** L1(메모리) → L2(Valkey Exact) → L3(시맨틱) 순으로 조회하되, 모든 계층을 테넌트·모델·시스템 프롬프트·툴 스키마·가드레일 정책 버전 단위로 격리합니다. 텍스트 단건 chat만 시맨틱 캐시를 쓰고, 이미지·오디오·rerank는 아예 캐시하지 않으며, 정상 종료하지 않은 스트림은 저장하지 않습니다. 다른 테넌트의 응답이 섞일 수 없는 보수적 설계입니다.

**두 단계 라우팅.**
1. *모델 선택*: 가상 모델(`auto` 등)과 규칙, 폴백 체인으로 실제 모델을 정합니다. 응답 첫 바이트 전에만 폴백하고, 해당 모델의 엔드포인트가 모두 막혀 있으면 호출 없이 다음 티어로 넘어갑니다.
2. *엔드포인트 선택*: 대화 앞부분 해시로 같은 대화를 같은 Pod에 붙여 KV 캐시 적중을 높이고, 한 Pod에 쏠리지 않도록 부하 상한(Bounded-Load)을 둡니다. KV 사용률이 90% 이상인 Pod는 피하고, 건강한 Pod가 있으면 `DEGRADED` Pod는 쓰지 않습니다.

---

## 2. Telemetry — NPU 한 장의 이상도 놓치지 않는다

노드마다 RSMD gRPC와 Kubelet PodResources를 결합해 **어느 Pod가 어느 카드를 쓰는지**까지 추적하고, 판정은 **서빙 엔드포인트(Pod) 단위**로 합니다. 같은 노드의 다른 Pod는 영향을 받지 않습니다.

- 열 스로틀링(`P6`/`P10`)이나 하트비트 지연 → 가중치 감쇠(`DEGRADED`)
- 시스템 Abort·Hang(`P12`), 헬스 이상, `TDR_EVENT`·`CP_EVENT`·`RSD_HARD_RESET`, 하트비트 만료 → 즉시 차단(`CIRCUIT_OPEN`)
- 모든 카드가 정상 상태로 **연속 복구된 뒤에만** 트래픽 재개
- 긴급 이벤트는 Valkey로 즉시 방송되어 다음 스냅샷을 기다리지 않고 차단됩니다

---

## 3. Operator — 모델은 YAML 한 장으로 선언한다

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

이 한 장에서 Operator가 만드는 것:

- **DRA `ResourceClaimTemplate`**: NPU 제품·개수·PCIe 루트 제약
- **Warm-up Job → Deployment**: 같은 이미지·같은 인자로 컴파일 캐시를 먼저 채우고, 성공해야만 롤아웃합니다. Warm-up이 실패해도 **기존 서빙은 건드리지 않고** `Degraded`로 알립니다. 레플리카만 바꾸면 Warm-up 없이 바로 반영됩니다.
- **컴파일 캐시 PVC**: CR을 지워도 보존되어 재배포 때 재사용합니다
- **모델 카탈로그**: Pod가 실제로 Ready인 모델만 게이트웨이 카탈로그에 등록되고, 롤아웃 중에는 이전 항목이 유지됩니다
- **사전 검증**: ATOM에 `vllm`, Rebel100의 미지원 조합, 블록 크기·FP8·병렬화 제약 위반 등을 리소스를 만들기 **전에** 거절하고 모든 위반 사유를 `status`에 남깁니다
- **LMCache 오프로드**: CPU·RDS 티어를 CR 필드 하나로 선택

### 대형 MoE를 위한 P/D 분리 (Rebel100)

`spec.disaggregation`을 추가하면 prefill(PP)·decode(DP+Expert Parallel) 두 역할의 Deployment, RoCE NIC가 포함된 DRA claim, KV 전송(NIXL), llm-d EPP·`InferencePool`·Gateway까지 한 번에 렌더링합니다. 두 역할이 반드시 같아야 하는 설정(모델·dtype·speculative config 등)은 구조적으로 어긋날 수 없게 만들었고, 게이트웨이는 이 풀을 **하나의 논리 엔드포인트**로 다룹니다. prefill 또는 decode 역할이 통째로 내려가면 풀을 차단하고 다음 티어 모델로 자동 폴백합니다.

---

## 왜 Rust인가

- **프로세스 하나로 지연 없이**: 게이트웨이 한 바이너리에 인증·가드레일·캐시·라우팅이 들어 있어 홉이 늘지 않습니다
- **논블로킹 계약**: ONNX 추론·토크나이징·대용량 해싱 같은 CPU 작업은 tokio I/O 스레드에서 분리된 전용 풀에서 돌립니다
- **순수 함수 중심 설계**: 렌더러·계획기(`plan`)·카탈로그 병합이 모두 부수효과 없는 함수라 골든 파일 테스트로 검증합니다

---

## 신뢰할 수 있는 이유

- **TDD로 만들었습니다.** 단위·통합·골든 테스트를 먼저 쓰고 구현했습니다. 게이트웨이는 Mock 업스트림으로, Operator는 가짜 API 서버와 실제 `kind` 클러스터로 검증합니다.
- **CI가 전부 확인합니다.** `fmt` · `clippy -D warnings` · 전체 테스트(Valkey 통합 포함) · `kind` 통합 · 매니페스트 검증 · 컨테이너 스모크.
- **설계 계약이 문서에 고정돼 있습니다.** 불변 규칙은 [ARCHITECTURE.md](ARCHITECTURE.md), 마일스톤과 검증 기준은 [ROADMAP.md](ROADMAP.md)에 있습니다.

---

## 시작하기

```bash
cargo test --workspace            # 외부 데몬 없이 단위·Mock 통합 테스트
deploy/smoke/smoke.sh             # Mock 서빙 → 게이트웨이 컨테이너 → 응답 (Docker 필요)
kubectl apply -k overlays/prod     # operator·gateway·telemetry·Valkey 설치 (이미지 레지스트리는 오버레이에서 지정)
kubectl apply -f deploy/k8s/base/samples/exaone-3-5-32b.yaml
```

설치 순서와 운영 가이드는 [deploy/SETUP.md](deploy/SETUP.md), 컴포넌트별 내부 설계와 명령은 `crates/*/DESIGN.md`에 있습니다.

---

## 현재 상태 (솔직하게)

| 영역 | 상태 |
|---|---|
| Gateway · Telemetry · Operator · 배포 매니페스트 · CI (M1~M6) | 구현 완료, 자동 테스트 통과 |
| 실제 NPU 노드 배포, DRA·RSMD 실장비 동작 | **아직 검증 전** (Mock·`kind`로 검증) |
| Rebel100 P/D의 RoCE KV 전송, llm-d EPP 플래그·이미지 | **아직 검증 전** (Rebellions 참조 설계 기반) |
| ONNX 가드레일·L3 시맨틱 캐시의 실모델 벤치마크 | 모델 파일 확정 후 검증 예정 |

Nopsy는 Rebellions NPU 현장에서 실제로 쓰이도록 설계되었고, 남은 검증은 실장비에서 하나씩 닫아 갈 계획입니다.

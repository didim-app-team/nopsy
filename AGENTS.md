# AGENTS.md
 
This file provides guidance to AI coding assistants (Claude Code, Codex, Gemini, ...) when working with code in this repository. `CLAUDE.md`와 `GEMINI.md`는 이 파일로의 심볼릭 링크다 — 정본은 `AGENTS.md` 하나.
 
에이전트·기여자가 **무엇을 어디서 읽고 어떻게 실행하는지**만 담는다. 불변 규칙은 [ARCHITECTURE.md](ARCHITECTURE.md), 일정은 [ROADMAP.md](ROADMAP.md).
 
## 1. Documentation layout (문서 용도)
 
각 문서는 하나의 명확한 용도만 가진다. 같은 내용을 여러 문서에 중복하지 않는다. 한쪽을 고칠 때 다른 쪽이 같이 바뀌어야 한다면 잘못 나눈 것이므로 합치거나 한쪽이 다른 쪽을 참조하게 만든다.
 
| 파일 | 용도 | 위치 |
|------|------|------|
| `AGENTS.md` (이 파일, 정본) ← `CLAUDE.md`, `GEMINI.md` 심볼릭 | 수행 방법 + 문서 레이아웃 + 현황 | 루트 |
| `ARCHITECTURE.md` | **계약사항(불변 규칙)** + 컴포넌트 *간* 인터페이스 형태(스키마·레이아웃·이벤트) | 루트 |
| `README.md` | 저장소 방문자용 소개 + 로컬 quickstart | 루트 |
| `ROADMAP.md` | 수행 계획(마일스톤·순서·미결정 항목) | 루트 |
| `MARKETING.md` | 제품 소개용 마케팅 문서(구현된 기능·현재 검증 상태만 서술; 계약·설계는 링크) | 루트 |
| `<comp>/DESIGN.md` | 컴포넌트 *내부* 설계. `## Commands`는 첫 코드 반입 시 추가 | `crates/*/`, `frontend/` |
 
규칙:
 
- **ARCHITECTURE.md §1 (계약) vs §2 이후 (형태).** §1은 "지켜야 하는 규칙(왜)" — 짧고 단정적. §2 이후는 "그 규칙을 구현하는 모양(어떻게)" — 스키마·필드·이벤트 목록. 규칙이 바뀌면 §1을 먼저 고치고 §2 이후를 따라 고친다. 두 부분을 다른 파일로 쪼개면 동기화 부담만 늘어 단일 문서로 둔다.
- **ARCHITECTURE.md vs `<comp>/DESIGN.md`.** ARCHITECTURE는 컴포넌트 *간*, 서브폴더 DESIGN은 해당 컴포넌트 *내부*. 두 쪽에 같은 내용을 적지 않는다.
- **README.md vs ARCHITECTURE.md / DESIGN.md.** README는 **인간 독자**(저장소 방문자·기여자)용이다. 계약·내부 설계는 README에 복사하지 않고 [ARCHITECTURE.md](ARCHITECTURE.md)·`<comp>/DESIGN.md`로 **링크만** 한다. 
- **배포 가능한 패키지·실행 하네스**에는 README를 둘 수 있다 — 해당 디렉터리 **로컬 사용법만**.
- 파일이 새로 생기거나 용도가 바뀌면 위 표를 즉시 갱신한다.
- 배포 런북은 `deploy/SETUP.md`, Kustomize 베이스는 `deploy/k8s/base/`, 프로덕션 이미지 핀은 `overlays/prod/`, PR/push CI는 `.github/workflows/ci.yml`, `main` 푸시·버전 태그(`v*`) 이미지 빌드·GHCR 푸시(`linux/amd64`+`linux/arm64` 멀티 아키텍처, 태그된 최근 3개 버전 보존, `latest`)는 `.github/workflows/image.yml`. 빈 stub을 만들지 않는다.
 
## 2. 수행 방법 (How we work in this repo)
 
- 계획·설계·구현 변경은 해당 문서를 먼저(또는 함께) 고친다: 계획 변경 → `ROADMAP.md`, 설계·규칙 변경 → `ARCHITECTURE.md`(또는 해당 컴포넌트의 `DESIGN.md`), 워크플로 변경 → 이 파일.
- 계획된 컴포넌트는 코드 전에 폴더와 `DESIGN.md`를 둘 수 있다. 코드가 처음 들어오는 컴포넌트는 그 폴더의 `DESIGN.md`를 함께 만들고, 이 파일의 §1 표 또는 `ARCHITECTURE.md` §1 계약사항을 필요 시 갱신한다.
- 컴포넌트에 첫 코드가 들어오면, 해당 폴더의 `DESIGN.md`에 **`## Commands`** 섹션을 추가해 빌드/실행/테스트 방법을 기록한다. 그 전까지는 비워둔다(존재하지 않는 명령을 만들어 적지 않는다).
- 개발은 TDD 방식으로 진행한다. (코드 스켈레톤 -> 테스트 코드 -> 기능 구현)
- 한국어/영어 혼용을 허용한다. 한 문서 내 일관성만 지킨다(현재 AGENTS/ARCHITECTURE/ROADMAP/DESIGN은 한국어 본문 + 영어 식별자).
 
## 3. Status
 
아키텍처 계약([ARCHITECTURE.md](ARCHITECTURE.md)) 및 마일스톤 계획([ROADMAP.md](ROADMAP.md)) 수립 완료 — **M1 (`nopsy-gateway` 코어) 구현 완료**, **M2 (telemetry·헬스 라우팅·가상 모델·폴백) 구현 완료**, **M3 (가드레일·감사 로그·멀티모달 보안) 구현 완료**, **M4 (L1/L2 Exact + L3 시맨틱 캐시) 구현 완료**, **M5 (operator CRD·렌더러·reconcile, deploy/k8s·SETUP·CI·컨테이너 스모크) 구현 완료**, **M6 (P/D 분리 렌더링·풀 서킷) 구현 완료**(실제 NPU·RoCE 스모크는 보류). **M7 (재고 기반 자동 배치 플래너·검증·재배치) 구현 완료**(실제 NPU 재고·할당·지표는 보류, ROADMAP §3 항목 11의 미확인 값 참고). **M8 (관리 API `nopsy-admin` + 관리 콘솔 `frontend/`) 구현 완료**, **M9 (RBLN Profiler 진단 세션) 구현 완료**(실제 NPU `.pb`·ATOM `transformers` 온라인 `/start_profile`은 보류, ROADMAP §3 항목 13). **M10 (가드레일·캐시·2단 라우팅 공유 crate) 계획** — 계약·일정·홉 계약(Vault·캐시 프로파일 전부·4xx 비폴백·Aura는 route trait만·embeddings·키 핫 리로드)과 `crates/nopsy-guardrail`·`nopsy-cache`·`nopsy-route`의 `DESIGN.md`까지 반영했고 코드는 미착수다. 가드레일·캐시·라우팅 구현은 아직 `nopsy-gateway` 내부 모듈이다. 실제 ONNX 모델 벤치마크·로드(`ml-onnx`)는 모델 파일 확정 후 검증(ROADMAP §3 항목 1). 실제 NPU 노드 배포·스모크는 보류(Mock·kind로 검증). K3s 컴파일 캐시 RWX는 1노드 로컬 NFS·2노드 이상 NAS(`deploy/SETUP.md` §1.1)이며, 실제 K3s Bound 스모크는 보류.

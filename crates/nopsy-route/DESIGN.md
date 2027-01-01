# nopsy-route DESIGN

2단 라우팅 라이브러리. 1단 `ModelRouter`, 2단 `EndpointRouter`. 계약·스키마는 [ARCHITECTURE.md](../../ARCHITECTURE.md) §1.7·§3.5·§3.7. 추출 일정은 [ROADMAP.md](../../ROADMAP.md) M10.

**현황:** 폴더와 이 문서만 있다. 구현·테스트는 아직 `crates/nopsy-gateway`의 `catalog`·`endpoints`·`affinity`·`health`·`health_router`·`valkey_sync` 모듈이다. 첫 코드가 들어오기 전에는 `## Commands`를 두지 않는다.

소비자는 `nopsy-gateway`다. Aura LLM Gateway는 이 crate를 쓰지 않고 `nopsy-common`의 `ModelRouter`·`EndpointRouter`를 직접 구현한다. 기본 빌드는 카탈로그·정적 엔드포인트·affinity다. feature `health`가 NPU 헬스 테이블·헬스 라우터·Valkey 스냅샷 동기화를 연다.

## 모듈 (추출 후)

| 모듈 | 책임 |
|------|------|
| `catalog` | `CatalogRouter` — 카탈로그 + 가상 모델 `ModelRouter`. 검증 실패 시 기존 테이블 유지 |
| `endpoints` | `StaticEndpointRouter` — 모델별 정적 엔드포인트 라운드로빈 |
| `affinity` | AGG `chat` 앵커 프리픽스 `prefix_hash` 계산 |
| `health` | feature `health`. `HealthTable`과 Staleness·긴급 서킷 판정 |
| `health_router` | feature `health`. `HealthAwareEndpointRouter` — Prefix-Affinity/Least-Loaded, KV ≥90% 우회, P/D `pick_pool` |
| `valkey_sync` | feature `health`. `nopsy:health:endpoint:*` 주기 읽기와 `nopsy:events:circuit` 구독 |

## 설계 결정

- trait 정본은 `nopsy-common`의 `ModelRouter`·`EndpointRouter`다. 라우팅 순서는 항상 1단 다음 2단이다.
- 직접 지정한 실제 모델은 후보 1개다. `aura + nopsy` 홉에서 Aura가 넘긴 실제 이름은 이 경로로 받는다.
- 헬스 스냅샷 스키마와 `classify`/`RecoveryMachine`은 `nopsy-common::health`에 남긴다. 이 crate는 테이블·선택·Valkey 소비만 갖는다. 스냅샷 생산은 `nopsy-telemetry`다.
- Aura 라우팅은 이 crate 밖이다. Aura `Resolution`에 해당하는 값은 `aura.route`(`tier`·`reason`·`model_selected`·`pin`)를 담고, 공급자 `baseUrl`·`apiKeyEnv`·`fixed_model`은 Aura 구현이 갖는다.
- 현행 카탈로그·헬스 라우팅 동작의 상세는 추출이 끝날 때까지 [nopsy-gateway DESIGN](../nopsy-gateway/DESIGN.md)의 해당 모듈 행이 정본이다. 추출 뒤 그 내용을 이 문서로 옮긴다.

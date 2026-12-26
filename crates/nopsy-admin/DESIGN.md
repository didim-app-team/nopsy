# nopsy-admin DESIGN

관리 API(`admin_listener`) 및 관리 콘솔 정적 파일 서버. 계약과 경로 스키마는 [ARCHITECTURE.md](../../ARCHITECTURE.md) §1.12·§3.11을 따르며 여기서는 크레이트 내부 구조만 기록한다.

## 모듈

| 모듈 | 책임 |
|------|------|
| `config` | `AdminConfig` 로드(`admin.yaml`). 리스너 주소, 대상 K8s 네임스페이스·리소스 이름, 토큰 해시 파일 경로, `valkey_url`, 정적 콘솔 디렉터리(`static_dir`), 스크레이프 주기(`5s`)·보관 시간(`1800s`)·이벤트 상한(`500`) |
| `auth` | `TokenVerifier` — `token_sha256` 파일을 `ArcSwap`으로 보관하고 상수 시간 비교로 `Authorization: Bearer <token>` 검증. 부모 디렉터리 `notify` 워처로 무중단 핫 리로드(빈 값·비정상 해시 길이는 거부하고 기존 값 유지) |
| `error` | `AdminError` → `{"error": {"code", "message", "details"}}` 응답 매핑(`400`/`401`/`404`/`409`/`503`) |
| `valkey` | `AdminValkey` trait + `RealValkey`(`ConnectionManager` + Pub/Sub) + 단위 테스트용 인메모리 `FakeValkey` |
| `kube_store` | `kube::Client` 기반 K8s 정본 입출력(`Secret` `keys.yaml`, `ConfigMap` `nopsy-routing`·`nopsy-model-catalog`·`nopsy-placement-specs`, `NopsyModel` CR, 스크레이프 대상 `Pod` 목록). 쓰기는 `If-Match`(`resourceVersion`)를 강제하고 K8s `409`를 `AdminError::Conflict`로 변환 |
| `usage` | `YYYYMMDD` 달력 검증, 최대 35일 범위 제한, `nopsy:usage:{tenant}:{key}:{date}` 오른쪽 접미사 분해(`{model}:requests` 등, 모델명 내 `:` 허용), 필터링 및 `day\|key\|model` 집계 |
| `keys` | `KeyView`(`secret_sha256` 필드 원천 배제 + 당일 사용량·예산 소진율·활성 `inflight` 합산) 및 Step 8.2 키 발급·수정·회전·삭제 |
| `models` | `NopsyModel` 목록·상태·카탈로그 조합 조회와 Step 8.3 가상 모델(`nopsy_common::validate_catalog`)·`NopsyModel`(`nopsy_operator::validate`) 검증 후 편집·수동 재배치 어노테이션 기록 |
| `monitoring` | Step 8.4 Prometheus 텍스트 파서, 카운터 리셋 감지·히스토그램 버킷 선형 보간(p50/p95), `VecDeque` 고정 용량 링 버퍼(`30m`), 서킷 Pub/Sub 링 버퍼 + `broadcast` SSE 리플레이(`Last-Event-ID`) |
| `ops` | Step 8.4 `gateway.yaml` 자격 증명 마스킹 조회, `nopsy-placement-specs`(`products.yaml`·`defrag.yaml`) 조회·검증·저장 |
| `profiles` | M9 `NopsyProfile` 생성·삭제, Ready 이후 워밍업 4회, `/start_profile`·측정 요청·`/stop_profile`, `.pb` 목록·스트리밍. 트레이스는 디스크에 쓰지 않는다 |
| `audit` | `AuditSink` — 변경 작업마다 `{timestamp, action, target_kind, target_name, result}` NDJSON 기록(시크릿·토큰·해시 미포함) |
| `openapi` | `utoipa` OpenAPI 스키마 정의(`GET /api/admin/v1/openapi.json` 및 `nopsy-admin openapi` 서브커맨드) |
| `spa` | `static_dir` 정적 에셋 서빙(경로 탈출 차단) 및 비-API 경로 SPA `index.html` 폴백 |

## 내부 결정

1. **인증 경계**: `/healthz`와 정적 콘솔 에셋(`/` 등 비-API 경로)만 무인증으로 두고, `/api/admin/v1/*` 하위 모든 경로는 Bearer 미들웨어 뒤에 둔다.
2. **시크릿 비노출**: 조회 응답 타입 `KeyView`에는 해시·시크릿 필드를 두지 않는다. 발급·회전 시 생성하는 시크릿은 `_`를 포함하지 않는 32자 이상 hex 난수로 만들어 `gateway`의 `parse_token`(`rsplit_once('_')`)과 항상 호환되게 한다.
3. **공유 검증**: 가상 모델 검증은 `nopsy-common::validate_catalog`, `NopsyModel`·사양표 검증은 `nopsy-operator`의 순수 함수를 그대로 호출해 소비자와의 규칙 불일치를 원천 차단한다.

## Commands

```bash
cargo test -p nopsy-admin                          # 단위 + 인메모리 Valkey/Mock K8s(tower-test) 테스트
cargo run -p nopsy-admin -- openapi                # OpenAPI JSON 표준출력(콘솔 타입 생성 입력)
cargo run -p nopsy-admin -- run --config admin.yaml
```

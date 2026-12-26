# frontend DESIGN

Nopsy 관리 콘솔 SPA(React + Vite + TypeScript). 관리 API 계약과 경로 스키마는 [ARCHITECTURE.md](../ARCHITECTURE.md) §1.12·§3.11을 따르며 여기서는 콘솔 내부 구성만 기록한다.

## 디렉터리 및 모듈 구성

| 경로 | 책임 |
|------|------|
| `openapi.json` | `cargo run -p nopsy-admin -- openapi`가 출력한 OpenAPI 3.1 스키마 스냅샷(CI에서 최신 일치 검사) |
| `src/api/schema.d.ts` | `openapi-typescript`로 생성한 API 타입 정의(수기 API 인터페이스 정의 금지) |
| `src/api/client.ts` | `sessionStorage` Bearer 토큰 주입, `If-Match` 헤더 전달, `ErrorEnvelope`(`400`/`401`/`404`/`409`) 구조화 파싱, `fetch` `ReadableStream` 기반 SSE 리더(`Authorization` 및 `Last-Event-ID` 전달·재연결) |
| `src/state/auth.tsx` | `sessionStorage`(`nopsy_admin_token`) 전용 인증 컨텍스트. `401` 수신 시 즉시 세션 초기화 |
| `src/state/timeseries.ts` | 30분 시계열 초기 적재 + `since_unix_ms` 증분 병합·상한(`360`개/`30m`) 슬라이딩 윈도우 순수 함수 및 훅 |
| `src/components/PageHeader.tsx` | 모든 화면 공통 페이지 헤더(제목·설명 + 우측 메타(마지막 수집 시각·`resourceVersion`·미저장 변경)·주요 동작 버튼) |
| `src/components/TimeSeriesChart.tsx` | 외부 무거운 차트 의존성 없이 반응형 SVG 시계열 선 차트 + 서킷 이벤트 수직 마커 렌더링 |
| `src/views/OverviewView.tsx` | 개요: 초당 요청(RPS), 에러 비율, p95 지연, 캐시 적중률, 엔드포인트/서킷 요약 카드 + 최근 30분 미니 추이 |
| `src/views/MonitoringView.tsx` | 모니터링: 게이트웨이(`group_by` 전환)·NPU 칩별·배치 최근 30분 시계열 차트, `partial` 스크레이프 경고 배너, 서킷 이벤트 마커 및 실시간 SSE 피드 |
| `src/views/UsageView.tsx` | 사용량: 기간(`≤ 35일`)·`tenant_id`·`key_id`·`model`·`group_by` 필터, 요약 합계, 막대 차트 및 표 |
| `src/views/KeysView.tsx` | 키 관리: 목록·당일 예산 소진율·활성 `inflight`, 키 발급·시크릿 회전(평문 토큰 1회 모달 표시 후 재조회 불가), 한도·모델 수정(`If-Match`, 행 강조·취소), 폐기. 목록(좌) + 고정 발급 패널(우: 식별·권한·한도 묶음) 2단 배치 |
| `src/views/VirtualModelsView.tsx` | 가상 모델: 규칙·타깃 편집기(`resourceVersion` 동시성 제어, 저장 실패 시 서버 검증 `details` 목록 표시, 미저장 변경 표시·되돌리기) |
| `src/views/ModelsView.tsx` | 모델(`NopsyModel`): 상태·`placement` 성적표(`Pass`/`Warn`/`Unknown` 및 `conditions`), 수동 재배치 요청(`cards`), 삭제(위험 구역)·`replicas: 0` 시 모델명 정확 입력 후에만 버튼 활성화. 목록 옆 고정(sticky) 편집 패널에서 전용 폼(모델·NPU·레플리카, 엔진 `modelImpl`·배치·병렬화·KV 캐시·오프로딩·미디어 한도, 자동 배치 확장 옵션, `extraArgs` 자유 인자 및 P/D `disaggregation` 고급 JSON)과 원문 JSON 편집기를 양방향 전환하며 실시간 조합·예약 플래그 검증을 수행 |
| `src/views/ProfileView.tsx` | Profile: 모델·역할 선택, replica 1개일 때 모델명 확인, 세션 시작·워밍업·측정 요청 녹화·`.pb` 다운로드·세션 종료 |
| `src/views/OpsView.tsx` | 운영 설정: 마스킹된 `gateway.yaml` 읽기 전용 뷰어, `products.yaml` 사양표 편집기(행 단위 전용 폼·원문 JSON 양방향 전환, 장치/카드 2의 거듭제곱·중복 제품명·`dtypes` 실시간 검증, 미저장 변경 표시·되돌리기, 내장 기본값 불러오기, 현재 적용(`effective`) 사양 표·출처·`resourceVersion` 표시), `defrag` 스위치·한도 편집기 |

## 내부 결정

1. **수기 API 타입 금지**: 모든 요청·응답 타입은 `src/api/schema.d.ts`의 `components["schemas"]`와 `paths`에서 파생한다. `npm run check:openapi`가 Rust 바이너리 출력과 `openapi.json`·`schema.d.ts`의 동기화를 검증한다.
2. **토큰 보관과 SSE 인증**: 브라우저 기본 `EventSource`는 `Authorization` 헤더를 보낼 수 없으므로 `fetch` 스트림 파서(`src/api/client.ts`)로 `Authorization: Bearer <token>`과 마지막 수신 `id`(`Last-Event-ID`)를 직접 실어 보낸다. 토큰은 `localStorage`·쿠키에 절대 저장하지 않고 `sessionStorage`에만 둔다.
3. **증분 시계열 병합**: 진입 시 `since_unix_ms` 없이 호출해 `nopsy-admin`의 30분 링 버퍼를 즉시 그리고, 이후 5초 폴링에서는 마지막 샘플의 `scraped_at_unix_ms`를 `since_unix_ms`로 넘겨 새 점만 이어 붙인다(`src/state/timeseries.ts` 순수 병합 함수).

## Commands

```bash
cd frontend
npm ci
npm run generate:api     # ../crates/nopsy-admin OpenAPI 출력 -> openapi.json -> src/api/schema.d.ts
npm run lint             # tsc --noEmit 타입·린트 검사
npm test                 # Vitest + Testing Library 단위·컴포넌트 테스트
npm run build            # 프로덕션 정적 번들 빌드 (dist/)
npm run test:e2e         # Playwright 브라우저 E2E 테스트 (Mock admin API 서버 자동 기동)
```

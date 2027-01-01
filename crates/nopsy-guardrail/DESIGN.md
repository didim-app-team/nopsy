# nopsy-guardrail DESIGN

입출력 가드레일과 멀티모달 미디어 검증 라이브러리. 계약·스키마는 [ARCHITECTURE.md](../../ARCHITECTURE.md) §1.4·§1.9·§3.4·§3.9. 추출 일정은 [ROADMAP.md](../../ROADMAP.md) M10.

**현황:** 폴더와 이 문서만 있다. 구현·테스트는 아직 `crates/nopsy-gateway`의 `guardrail`·`media` 모듈이다. 첫 코드가 들어오기 전에는 `## Commands`를 두지 않는다.

소비자는 `nopsy-gateway`와 Aura LLM Gateway다. HTTP 오류 매핑·감사 싱크·메트릭은 소비자에 남긴다.

## 모듈 (추출 후)

| 모듈 | 책임 |
|------|------|
| `guardrail` | `Guardrail` 엔진(`GuardrailEngine`). 입력 텍스트 필드를 `ScanFilter(Input)`로 처리하고 `InputVerdict`를 돌려준다 |
| `patterns` | 시크릿·PII 패턴 표와 검증기(RRN·Luhn·SSN·IBAN mod97) |
| `scanner` | 후보 탐색 + DFA liveness. 최대 일치 길이 `MAX_MATCH_LEN = 200`바이트 |
| `filter` | `ScanFilter` Hold-back. UTF-8 문자 경계를 보존한다 |
| `vault` | 요청별 `HMAC-SHA256` Vault. `[[PII:TYPE:HEX12]]` |
| `fields` | 검사 대상 텍스트 필드 방문자 |
| `sse` | `SseGuard`/`guard_stream`. 출력 델타만 필터링한다 |
| `classifier` | `MlGuard` — 유한 스레드풀·대기열·타임아웃. 기본 `fail_closed` |
| `onnx` | `ml-onnx` feature의 `OrtScorer` |
| `media` | 이미지 `data:` URI·원격 URL 검증, `mm_limits`, SSRF 차단, 오디오 형식. 원격 fetch는 feature `media` |

## 설계 결정

- trait 정본은 `nopsy-common`의 `GuardrailEngine`이다. 이 crate는 그 구현을 제공한다.
- `media` 오류는 이 crate의 `MediaError`로 두고, `nopsy-gateway`의 `ApiError`에 의존하지 않는다. HTTP 상태·`code` 매핑은 소비자가 한다.
- `ml-onnx` feature가 없거나 모델을 읽지 못하면, 설정에 `guardrail_ml`이 있는 소비자는 기동을 실패시킨다. ML 설정 타입은 이 crate에 두고 `nopsy-gateway`의 `MlSettings`에 의존하지 않는다.
- 정규식 검사가 이미 `BLOCKED`면 ML은 호출하지 않는다.
- `guard_stream`의 스트림 오류는 `reqwest`에 묶지 않고 제네릭으로 둔다. Aura는 `check_input`을 axum 핸들러에서 돌리고, 출력은 `OutputGuard::text_filter()`를 델타에 물린다. 스트림 중 차단은 Aura 기존 스트림 오류 이벤트(`error` + `status`)로 보낸다.
- 입력 가드레일 `REDACTED`는 캐시 `BYPASS`의 입력이다. 캐시 자체는 `nopsy-cache`가 판정한다.
- `vault_roundtrip`이 `false`인 키(ARCHITECTURE §3.13 홉 키)는 Vault 가명화·복원과 ML 분류를 하지 않는다. 시크릿·인젝션 패턴·정책 위반은 계속 차단하고, 남은 PII가 있으면 두 번째 Vault를 열지 않고 차단한다. 기본값은 `true`다. ML은 Aura 앞문만 켠다.
- 현행 스캐너·Hold-back·Vault·SSE·미디어 동작의 상세는 추출이 끝날 때까지 [nopsy-gateway DESIGN](../nopsy-gateway/DESIGN.md)의 가드레일·ML·미디어 절이 정본이다. 추출 뒤 그 절을 이 문서로 옮긴다.

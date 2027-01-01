# nopsy-guardrail DESIGN

입출력 가드레일과 멀티모달 미디어 검증 라이브러리. 계약·스키마는 [ARCHITECTURE.md](../../ARCHITECTURE.md) §1.4·§1.9·§3.4·§3.9. 추출 일정은 [ROADMAP.md](../../ROADMAP.md) M10.

**현황:** 구현·테스트는 이 crate에 있다. `nopsy-gateway`는 path로 다시 붙인다. 가드레일·ML·미디어 동작의 상세는 아래와 이 문서 §모듈을 정본으로 한다.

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
- `vault_roundtrip`이 `false`인 키(ARCHITECTURE §3.13 홉 키)는 Vault 가명화·복원과 ML 분류를 하지 않는다. 시크릿·인젝션 패턴·정책 위반은 계속 차단하고, chat·embeddings 모두 남은 PII가 있으면 두 번째 Vault를 열지 않고 차단한다. 기본값은 `true`다. ML은 Aura 앞문만 켠다.
- HTTP `code` 매핑은 소비자가 한다. `nopsy-gateway`는 `error.rs`에서 `MediaError`를 `ApiError`로 바꾼다.

## 가드레일

- **엔진**: `Guardrail::check_input`이 요청 본문의 텍스트 필드(`fields::visit_input_texts`)를 `ScanFilter(Input)`로 한 번에 처리한다. 결과 `InputVerdict { action, triggered, output }` — `output`은 요청별 `Vault`를 쥔 `OutputGuard`다. 시크릿으로 `BLOCKED`면 Vault를 즉시 `wipe`하고 `output`은 없다. `CanonicalRequest.vault_roundtrip`이 `false`면 가명화하지 않고 남은 PII를 차단하며 ML도 호출하지 않는다.
- **스캐너**: `meta::Regex::new_many`로 후보 시작점을 찾고, 같은 시작점에서 패턴 우선순위 순으로 anchored 재탐색 → 경계 규칙(숫자/영숫자 이웃) → 검증기(RRN·Luhn·SSN·IBAN mod97)를 통과한 첫 일치를 채택한다. 최대 일치 길이는 `MAX_MATCH_LEN = 200`바이트.
- **Hold-back**: `ScanFilter`는 버퍼에서 확정 일치를 처리한 뒤, (a) 마지막 일치가 이후 입력으로 더 길어지거나 다른 패턴이 될 수 있거나(`Scanner::is_live`), (b) 접미부가 어떤 패턴의 접두사(`live_tail_start`, `MatchKind::All` 비최소화 dense DFA, anchored 전용)이면 그 지점부터 보류하고 앞부분만 내보낸다. 버퍼는 `String`이라 UTF-8 문자 경계가 깨지지 않는다. 이메일 로컬 파트 규칙 때문에 마지막 "단어"는 공백 등 구분자나 종료 전까지 보류된다. 청크 분할에 결과가 불변임을 전수 2분할 + 의사난수 N분할 테스트로 검증한다. DFA 최소화(`minimize`)는 빌드 시간이 비현실적이라 쓰지 않는다.
- **Vault**: `HMAC-SHA256(요청별 난수 키, TYPE‖0‖값)` 앞 6바이트 hex → `[[PII:TYPE:HEX12]]`. 원문은 `Zeroizing<String>`, 키는 `Zeroizing<[u8;32]>`. `Arc<Vault>`는 `OutputGuard`와 살아 있는 필터들이 공유하며 마지막 참조가 사라지면(스트림 종료·끊김) `Drop`에서 `wipe`한다. 홉 키는 기존 Vault 토큰을 복원·재토큰화하지 않고 그대로 통과시킨다.
- **SSE**: `SseGuard`는 줄 단위로 버퍼링해 `data:` JSON의 `choices[].delta.{content,reasoning_content,reasoning}`·`choices[].text`만 `(choice.index, 필드)`별 필터로 처리하고, 변경이 없는 프레임은 원본 바이트 그대로 통과시킨다. `finish_reason` 프레임과 `[DONE]`/스트림 종료에서 보류 텍스트를 flush한다(합성 프레임). 시크릿이면 해당 프레임까지만 내보내고 `event: error` + `output_policy_violation` 프레임 후 종료한다(`[DONE]` 없음).
- **ML**: `classifier::MlGuard` — 유한 스레드풀 + 대기열 + 타임아웃. 정규식 검사가 이미 `BLOCKED`면 ML은 호출하지 않는다. `ml-onnx`의 `onnx::OrtScorer`가 `Scorer`를 구현한다.

## 미디어

- **이미지**: `validate_images`가 `image_url`을 모아 `max_images`를 다운로드 전에 검사하고, `data:image/{png,jpeg,webp};base64`는 블로킹 풀에서 디코딩·헤더 파싱한다. 한도는 호출자가 넘긴 `mm_limits`(없으면 `DEFAULT_LIMITS`).
- **원격 URL**: feature `media`에서만 `https` fetch. `allowed_image_hosts` 정확 일치만 `HttpsFetcher`로 내려받아 `data:` URI로 치환한다. 해석된 IP 중 하나라도 차단 대역이면 거절하고, 검증한 주소로 연결을 고정하며 프록시·리다이렉트를 따르지 않는다.
- **오디오**: 확장자(`wav|mp3|flac|m4a|ogg|webm`)와 매직바이트 일치를 검사한다.

## Commands

```bash
cargo test -p nopsy-guardrail
cargo test -p nopsy-guardrail --features ml-onnx
```

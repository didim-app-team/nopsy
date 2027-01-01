# nopsy-gateway DESIGN

OpenAI·Cohere Rerank·Ollama 호환 인그레스 프록시. 계약·스키마는 [ARCHITECTURE.md](../../ARCHITECTURE.md) §1, §3.1~§3.9를 따르며 여기서는 내부 구조만 기록한다. 공유 crate 추출은 [ROADMAP.md](../../ROADMAP.md) M10 계획이며, 아래 모듈은 추출 전 현행 소유다. 추출 뒤 `guardrail`·`media`는 [nopsy-guardrail](../nopsy-guardrail/DESIGN.md), `cache`는 [nopsy-cache](../nopsy-cache/DESIGN.md), `catalog`·`endpoints`·`affinity`·`health`·`health_router`·`valkey_sync`는 [nopsy-route](../nopsy-route/DESIGN.md)가 갖고, 이 crate는 trait 구현을 주입한다. 인증·쿼터·메트릭·감사는 이 crate에 남긴다. `aura + nopsy` 홉 와이어는 ARCHITECTURE §3.13. 홉 키 `vault_roundtrip: false`이면 이 게이트웨이는 Vault 가명화·복원과 ML 분류를 하지 않고 검사·차단만 한다.

## 모듈

| 모듈 | 책임 |
|------|------|
| `state` | `AppState` — trait 객체(`KeyStore`, `ModelRouter`, `EndpointRouter`, `GuardrailEngine`)와 `reqwest::Client` 보관 |
| `keystore` | `StaticKeyStore` — `Bearer nopsy_<key_id>_<secret>` 검증(SHA-256 상수시간 비교). `ArcSwap` 테이블 + `replace()`로 무중단 교체 |
| `reload` | `watch_file` — `notify`로 부모 디렉터리를 감시해(K8s Secret/ConfigMap 심볼릭 링크 교체 대응) 변경 시 콜백 호출. 파싱 실패 시 기존 테이블 유지. `keys.yaml`, `models.yaml`, `virtual_models.yaml`이 공유 |
| `ollama` | Ollama ↔ OpenAI 순수 변환기와 `SseToNdjson`(청크 경계 버퍼링). 요청은 진입 시 OpenAI 형태로 변환되어 이후 파이프라인을 공유 |
| `estimator` | `ApproxTokenEstimator` — 텍스트 UTF-8 바이트/3(올림, 보수적), 이미지당 고정 `5350`토큰(`4194304px/784`, 헤더 기반 정밀화는 M3.3), 오디오 바이트/160(≈25tok/s, 최저 4 kB/s 가정), embedding·rerank는 입력 문자열 합 |
| `metrics` | `Metrics` — `prometheus` 레지스트리와 §3.8 메트릭 전부. `Obs`(요청 관측 핸들)는 핸들러 시작 시 `unknown` 라벨로 만들어지고 인증·라우팅 단계에서 `tenant_id`·`model`이 채워지며, 승인 후 `Settlement`로 이동해 종료 시(정상·오류·끊김) 요청 수·지연·토큰을 한 번만 기록한다. 거절(4xx/5xx)은 핸들러 바깥에서 `Obs::reject`. `key_id`는 라벨로 쓰지 않는다 |
| `quota` | `ValkeyQuotaLimiter` — acquire/settle 두 Lua 스크립트. `Settlement`(RAII)이 종료 경로(정상·비정상·클라이언트 끊김)를 모두 한 곳에서 정산 |
| `catalog` | `CatalogRouter` — 카탈로그 + 가상 모델 `ModelRouter`. `ArcSwap` 테이블을 `reload_from(models, virtual_models)`로 교체하며 **검증 실패(이종 `task` 타깃·미등록 타깃·이름 중복·빈 `default_targets`) 시 기존 테이블 유지**. 가상 모델은 규칙을 위에서부터 평가해 처음 일치한 `targets`(없으면 `default_targets`)를 쓰고, 모달리티 미지원·`max_model_len < 추정 입력(이미지 토큰 포함)+max_tokens` 타깃을 제외한 뒤 `tier`별로 `weight`에 따라 하나씩 골라(`request_id` 해시, 결정적) `max_fallback_attempts+1`개까지 후보 순서를 만든다. 직접 지정한 실제 모델은 후보 1개이며 `max_model_len` 필터는 적용하지 않는다 |
| `endpoints` | `StaticEndpointRouter` — 모델별 정적 엔드포인트 라운드로빈(텔레메트리 없는 개발·소규모 배포용) |
| `health` | `HealthTable` — 스냅샷 테이블과 Staleness 판정(`>15s` DEGRADED, `>30s` CIRCUIT_OPEN, 스냅샷 `updated_at_unix_ms` 기준)·긴급 서킷 이벤트 반영. `valkey_sync`가 `2s`마다 `nopsy:health:endpoint:*`를 읽어 교체하고 `nopsy:events:circuit`를 구독 |
| `affinity` | AGG `chat` 앵커 프리픽스 `prefix_hash` 계산(ARCHITECTURE §3.5) |
| `health_router` | `HealthAwareEndpointRouter` — 스냅샷 기반 후보 선택(Prefix-Affinity/Least-Loaded, KV ≥90% 우회). 로컬 in-flight는 `Picked.guard`가 `Settlement`에 실려 요청 종료 시 해제 |
| `error` | `ApiError` → OpenAI 형식 오류 JSON(`error.type/code/message`) |
| `handlers` | 5개 경로 핸들러. 인증 → 파싱 → `ModelRouter` → 태스크·모달리티 검사 → 가드레일 → 엔드포인트 선택 → 프록시 |
| `proxy` | 업스트림 호출·SSE 중계, 응답 헤더(`x-nopsy-*`) 부착. 출력 가드(`OutputCtx`)가 있으면 비스트리밍은 본문 검사 후 헤더 확정, SSE는 `guard_stream` → `tap` 순으로 감싼다 |
| `cache` | M4.1 Exact 캐시 + M4.2 L3(`semantic`: `InMemoryVectorStore` 평면 코사인·`SemanticCache`·`onnx_embed`[`ml-onnx`]). `policy`(BYPASS 판정·`namespace_hash`·키 정규화) · `store`(`TieredCache`: L1 `moka` + L2 `CacheStore`[`ValkeyCache`/`MemoryCache`]) · `record`(비스트리밍 JSON·SSE 기록기: 정상 완결·크기·출력 가드 `ALLOW` 확인 후 적재, SSE 리플레이). 조회는 `admit` 뒤, 적재는 `relay_settled`에서 한다 |
| `audit` | `AuditRecord`(ID·열거형·수치·스캐너 이름만, 원문·시크릿·이미지 없음)와 `AuditSink`(`WriterAudit` NDJSON stdout/파일, `MemoryAudit`). `AuditCtx`는 `prepare`에서 `Obs`에 붙고 요청 종료(정상·거절·끊김) 시 `Obs::record`가 한 번 기록한다. 출력 판정은 `SharedAction`(최댓값 병합)으로 응답 경로에서 전달 |
| `media` | M3.3 미디어 검증(아래 §미디어). `header`(PNG/JPEG/WebP 해상도) · `ssrf`(차단 대역·`HttpsFetcher`) · `audio`(확장자+매직바이트) · `validate_images` |
| `guardrail` | M3.1 가드레일(아래 §가드레일). `patterns`(패턴 표·검증기) · `scanner`(후보 탐색 + DFA liveness) · `filter`(`ScanFilter`, Hold-back) · `vault` · `fields`(검사 대상 필드 방문자) · `sse`(`SseGuard`/`guard_stream`) · `Guardrail`(엔진) |

## 요청 흐름과 결정

1. 인증 실패 `401`, `allowed_models`에 없는 이름 `403`, 미등록 모델 `404`.
2. 경로 태스크와 모델 `task` 불일치, 미허용 모달리티는 업스트림 호출 전에 `400 unsupported_task_or_modality`.
3. 업스트림 본문의 `model`은 `ModelRouter`가 고른 실제 모델명으로 치환한다. `chat`의 `stream: true`에는 `stream_options.include_usage = true`를 강제한다(기존 `stream_options` 필드는 보존).
4. STT는 `multipart`를 필드 단위로 읽어 `model`을 치환한 뒤 재구성하여 전달한다. 본문 상한은 `max_audio_upload_bytes`(기본 25 MiB). 포맷 검증은 M3.3.
5. **쿼터**: 라우팅 검증을 통과한 요청만 `acquire`한다(잘못된 요청이 쿼터를 소모하지 않음). Lua는 일 예산 → inflight(만료 리스 수거 후 `ZCARD`) → RPM → TPM 순으로 **검사만 먼저** 하고 모두 통과했을 때만 증가시킨다(부분 증가 없음). 거절은 `429` + `code`(`rpm_limit`·`tpm_limit`·`inflight_limit`·`daily_budget_exceeded`), Valkey 장애는 fail-closed `503`. 정산은 `usage`가 있으면 `(prompt+completion) − 선차감`만큼 TPM을 보정하고 `nopsy:usage:*`를 `HINCRBY`, 캐시 적중이면 선차감을 환불하고 `requests`·`cache_hits`만 올린다. 비정상 종료(`usage = None`)는 리스만 반납한다. 업스트림 응답에 `usage`가 없으면(STT 등) 선차감 추정치를 `prompt_tokens`로 정산한다.
6. **메트릭**: `metrics_listener`(별도 포트, `metrics_listen` 설정)의 `/metrics`만 노출하고 공개 라우터에는 `/metrics` 경로가 없다. 인증 전 거절은 `tenant_id="unknown"`, 모델 해석 전 거절은 `model="unknown"`으로 기록해 클라이언트 입력이 라벨 카디널리티를 키우지 않게 한다.
7. **폴백**(`handlers::dispatch`): 응답 헤더 전 연결 실패·타임아웃·`429`·`5xx`이면 다음 후보 모델로 넘어가고(`nopsy_model_fallbacks_total`), 후보 모델의 엔드포인트가 모두 `CIRCUIT_OPEN`이면 호출 전에 건너뛴다. `429` 외 `4xx`는 그대로 반환하며 마지막 후보의 오류는 가공 없이 반환한다. 폴백 응답은 `x-nopsy-cache-status: BYPASS`(캐시 비저장)이고 `x-nopsy-resolved-model`·정산·메트릭은 최종 모델 기준이다. 쿼터 선차감은 최초 한 번만 한다. 라우팅 결과(`RoutingInfo`: `route_rule`, `fallback_attempts`, `endpoint_id`, `routing_mode`, `prefix_hash`)는 `Routed`가 보유하며 M3.2 `AuditRecord.routing`이 사용한다. `x-nopsy-route-hint` 요청 헤더가 `route_hint` 규칙 조건에 쓰인다.
8. **P/D 풀**(M6.2): 카탈로그의 `pool_endpoint`가 있는 모델은 `HealthAwareEndpointRouter::pick_pool`이 풀 URL 하나를 논리 엔드포인트(`pool:<model>`, 모드 `pool`)로 돌려준다. Pod 선택은 llm-d EPP 몫이다. `serving_role`이 `prefill`인 Pod 전체 또는 `decode`인 Pod 전체가 `CIRCUIT_OPEN`(스냅샷 부재 포함)이면 풀이 `CIRCUIT_OPEN`이라 호출 없이 다음 티어로 폴백하고, 일부 Pod만 차단되면 풀을 유지한다.
9. SSE는 `usage` 정산을 위해 `tap`으로 감싸 중계하며, 출력 가드가 있으면 그 앞단에서 텍스트 델타만 필터링한다.

## 가드레일 (M3.1)

- **엔진**: `Guardrail::check_input`이 요청 본문의 텍스트 필드(`fields::visit_input_texts`)를 `ScanFilter(Input)`로 한 번에 처리한다. 결과 `InputVerdict { action, triggered, output }` — `output`은 요청별 `Vault`를 쥔 `OutputGuard`이며 `Routed.output_guard`에 실려 응답 중계가 소비한다(`chat`·`audio_transcription`만, embedding·rerank는 `None`). 시크릿으로 `BLOCKED`면 Vault를 즉시 `wipe`하고 `output`은 없다.
- **스캐너**: `meta::Regex::new_many`로 후보 시작점을 찾고, 같은 시작점에서 패턴 우선순위 순으로 anchored 재탐색 → 경계 규칙(숫자/영숫자 이웃) → 검증기(RRN·Luhn·SSN·IBAN mod97)를 통과한 첫 일치를 채택한다. 최대 일치 길이는 `MAX_MATCH_LEN = 200`바이트.
- **Hold-back**: `ScanFilter`는 버퍼에서 확정 일치를 처리한 뒤, (a) 마지막 일치가 이후 입력으로 더 길어지거나 다른 패턴이 될 수 있거나(`Scanner::is_live`), (b) 접미부가 어떤 패턴의 접두사(`live_tail_start`, `MatchKind::All` 비최소화 dense DFA, anchored 전용)이면 그 지점부터 보류하고 앞부분만 내보낸다. 버퍼는 `String`이라 UTF-8 문자 경계가 깨지지 않는다. 이메일 로컬 파트 규칙 때문에 마지막 "단어"는 공백 등 구분자나 종료 전까지 보류된다. 청크 분할에 결과가 불변임을 전수 2분할 + 의사난수 N분할 테스트로 검증한다. DFA 최소화(`minimize`)는 빌드 시간이 비현실적이라 쓰지 않는다.
- **Vault**: `HMAC-SHA256(요청별 난수 키, TYPE‖0‖값)` 앞 6바이트 hex → `[[PII:TYPE:HEX12]]`. 원문은 `Zeroizing<String>`, 키는 `Zeroizing<[u8;32]>`. `Arc<Vault>`는 `OutputGuard`와 살아 있는 필터들이 공유하며 마지막 참조가 사라지면(스트림 종료·끊김) `Drop`에서 `wipe`한다.
- **SSE**: `SseGuard`는 줄 단위로 버퍼링해 `data:` JSON의 `choices[].delta.{content,reasoning_content,reasoning}`·`choices[].text`만 `(choice.index, 필드)`별 필터로 처리하고, 변경이 없는 프레임은 원본 바이트 그대로 통과시킨다. `finish_reason` 프레임과 `[DONE]`/스트림 종료에서 보류 텍스트를 flush한다(합성 프레임). 시크릿이면 해당 프레임까지만 내보내고 `event: error` + `output_policy_violation` 프레임 후 종료한다(`[DONE]` 없음). Ollama 경로는 OpenAI SSE에 가드를 적용한 뒤 `SseToNdjson`이 오류 프레임을 `{"error": ...}` NDJSON 한 줄로 변환한다.
- **헤더 규칙**: 비스트리밍은 본문 검사 후 `x-nopsy-guardrail-action`에 입력·출력 판정을 병합한다(출력 `BLOCKED` → `400 output_policy_violation` + `BLOCKED` 헤더). SSE는 헤더가 먼저 나가므로 입력 판정만 반영하고 출력 판정은 `nopsy_guardrail_actions_total{stage="output"}`와(M3.2) `AuditRecord`에 기록한다.
- **캐시**: 입력이 `REDACTED`면 캐시 저장·조회를 우회해야 한다(M4에서 `cache_status = BYPASS`로 강제).

## Exact 캐시 (M4.1)

- **순서**: `prepare`(라우팅·가드레일) → `admit`(쿼터) → `cache::policy::decide` → 적중이면 `cache_hit`(토큰 환불, `requests`·`cache_hits`만 집계, 풀 `cache`) / 미적중이면 업스트림 호출. 판정은 캐시 미설정이어도 수행해 헤더에 `MISS`(대상) 또는 `BYPASS`(비대상)를 반영한다.
- **적재**: `relay_settled`가 `CacheWrite`를 받아 비스트리밍은 응답 직렬화 직후, SSE는 `record_stream`이 스트림 정상 종료 시점에(클라이언트가 끊으면 적재 없음) 아래 조건을 모두 만족할 때만 저장한다 — 출력 가드 `ALLOW`, `chat`의 모든 choice `finish_reason == "stop"`(SSE는 `[DONE]`·오류 이벤트 없음 포함), 크기 ≤ `max_cacheable_response_bytes`, 폴백 없음. L1 적재는 동기, L2는 백그라운드 태스크다.
- **키/우회 규칙**은 ARCHITECTURE §3.3이 단일 출처다(`policy.rs` 단위 테스트가 규칙을 고정). Ollama 경로·`rerank`·STT·멀티모달은 항상 `BYPASS`.
- **알려진 한계**: 입력 가드레일 `REDACTED`는 키 계산 전에 우회되므로 PII가 포함된 요청은 어떤 계층에도 남지 않는다. 캐시 적중은 출력 가드를 다시 거치지 않는다(적재 시 `ALLOW`만 저장하므로 불필요).

## L3 시맨틱 캐시 (M4.2)

- **조회**: Exact(L1·L2) 미적중 후, `policy`가 만든 `SemanticQuery`(키에서 활성 + 텍스트 싱글턴 `chat`)가 있을 때만 `SemanticCache::lookup` → 임베딩(`embed_timeout_ms` 예산, 실패·초과 = Miss) → `VectorStore::search`(ns·만료·임계값) → blob 조회. blob이 없으면(Valkey TTL 만료) Miss 처리하고 stale 벡터 엔트리를 백그라운드에서 `delete`한다.
- **적재**: Exact 적재 조건을 통과한 응답만(`CacheWrite::put`) blob(`nopsy:cache:blob:<sha>`, `l3_ttl_secs`) + 벡터를 백그라운드로 저장하며, 조회 때 계산한 임베딩을 재사용한다.
- **구현체**: `VectorStore` 기본 구현은 프로세스 내 평면 검색(레플리카 간 벡터 비공유; ROADMAP §3 잠정 결정). 임베딩은 `OrtEmbedder`(마스크 평균 풀링 + L2 정규화). 실모델 검증은 `NOPSY_TEST_EMBED_MODEL`·`NOPSY_TEST_EMBED_TOKENIZER`·`ORT_DYLIB_PATH`로 `--ignored` 실행.

## ML 분류기와 감사 로그 (M3.2)

- **예산**: `guardrail::classifier::MlGuard` — 유한 스레드풀(`threads`) + 유한 대기열(`queue`, `try_send` 실패 = 포화) + `timeout`(대기열+추론). 포화·타임아웃·오류는 `fail_closed`(기본)면 차단, `fail_open`이면 통과하며 사유가 `triggered_scanners`(`ml_saturated`·`ml_timeout`·`ml_error`·`ml_injection`)에 남는다. 정규식 검사가 이미 `BLOCKED`면 ML은 호출하지 않는다. 분류 입력은 가명화 후 텍스트 필드를 합친 것(앞·뒤 4096자로 절단).
- **추론기**: `Scorer` trait. `ml-onnx` feature는 `onnx::OrtScorer`(`ort`는 `libonnxruntime`을 동적 로드, `tokenizers`)로 INT8 ONNX 시퀀스 분류 모델을 구현한다(`injection_index` 클래스 확률 = softmax). 설정(`guardrail_ml`)이 있는데 feature가 없거나 모델을 읽지 못하면 기동 실패다. 실제 모델 검증은 `NOPSY_TEST_ONNX_MODEL`·`NOPSY_TEST_ONNX_TOKENIZER`·`ORT_DYLIB_PATH`를 주고 `--ignored`로 실행한다.
- **감사**: `audit_log`(`-`=stdout 또는 파일 경로)를 설정하면 요청당 한 줄 NDJSON을 쓴다. 입력 차단(`400`)도 기록된다. `x-nopsy-guardrail-action` 헤더는 비스트리밍이면 입력·출력 판정을 병합하고, SSE는 헤더가 먼저 나가므로 입력 판정만 담으며 출력 판정은 `AuditRecord.guardrail.output_action`과 `nopsy_guardrail_actions_total{stage="output"}`에만 남는다.

## 미디어 검증 (M3.3)

- **이미지**: 라우팅(모달리티 검사) 뒤·가드레일 앞에서 `validate_images`가 `image_url`을 모두 모아 `max_images`를 다운로드 전에 검사하고, `data:image/{png,jpeg,webp};base64` 는 블로킹 풀에서 디코딩·헤더 파싱(`max_image_bytes`, `max_pixels`, 선언 MIME과 실제 형식 일치)한다. 한도는 후보 첫 모델의 `mm_limits`(없으면 `DEFAULT_LIMITS` 4장·10 MiB·4194304px). 선차감 이미지 토큰은 고정 `IMAGE_TOKENS`에서 헤더 해상도 기반 `ceil(w*h/784)` 합으로 정밀화한다.
- **원격 URL**: `https` + `allowed_image_hosts` 정확 일치(대소문자 무시, 사용자정보 불가)만 `HttpsFetcher`로 내려받아 `data:` URI로 치환한다. 해석된 IP 중 하나라도 차단 대역(루프백·사설·링크로컬[메타데이터 `169.254.169.254`]·CGNAT·멀티캐스트·예약·문서용, IPv4 내장 IPv6[mapped/NAT64/6to4])이면 거절하고, 검증한 주소로 연결을 고정(`resolve`)하며 프록시·리다이렉트를 따르지 않고 `max_image_bytes`로 스트림을 끊는다. 오류: 호스트·스킴 `403 image_host_not_allowed`, 차단 IP `403 image_address_blocked`, 한도·형식 `400`(`too_many_images`·`image_too_large`·`image_resolution_too_large`·`unsupported_image_type`·`invalid_image`·`invalid_image_url`·`image_fetch_failed`).
- **오디오**: `audio_transcriptions`가 파일 파트의 확장자(`wav|mp3|flac|m4a|ogg|webm`)와 매직바이트 일치를 검사하고(`400 unsupported_audio`) 합계가 `max_audio_upload_bytes`를 넘으면 `400 audio_too_large`. 본문 자체는 `DefaultBodyLimit`(오디오 라우트 `max_audio_upload_bytes`, JSON 라우트 `max_json_body_bytes` 기본 64 MiB)로도 제한된다.

## Commands

```bash
cargo test -p nopsy-gateway                 # 단위 + Mock vllm 통합 테스트 (외부 데몬 불필요)
cargo test -p nopsy-gateway --test cache --test cache_l3   # M4 캐시 통합 테스트 (L2 Valkey 케이스는 --ignored)
cargo test -p nopsy-gateway --features ml-onnx   # ONNX 분류기 포함 빌드(실모델 테스트는 --ignored + NOPSY_TEST_ONNX_MODEL 등)
NOPSY_TEST_VALKEY_URL=redis://127.0.0.1:6390 cargo test -p nopsy-gateway -- --ignored   # Valkey 통합 (docker-compose.test.yml)
cargo run -p nopsy-gateway -- --config gateway.yaml
```

`gateway.yaml` 예시:

```yaml
listen: 0.0.0.0:8080
metrics_listen: 127.0.0.1:9090        # 선택. 인증 없는 /metrics 전용
valkey_url: redis://valkey:6379       # 생략 시 쿼터 비활성(개발 모드)
keys_file: /etc/nopsy/keys.yaml       # 파일 변경·SIGHUP으로 핫 리로드
models_file: /etc/nopsy/models.yaml
virtual_models_file: /etc/nopsy/virtual_models.yaml   # 선택. 최상위 `virtual_models:` 목록, 핫 리로드
internal_ollama:                      # 선택. 무인증 내부 Ollama 포트 → 기본 키 매핑
  listen: 127.0.0.1:11434
  default_key_id: vk_internal
health_routing: true                  # true면 Valkey의 telemetry 스냅샷으로 엔드포인트 선택(valkey_url 필수)
endpoints:                            # health_routing: false일 때만 쓰는 정적 라우팅
  exaone: ["http://vllm-exaone:8000"]
allowed_image_hosts: [img.corp.example]   # 선택. 원격 이미지 https 허용 호스트(기본: 인라인 data: 만)
cache:                                # 선택. 생략하면 캐시 비활성(항상 MISS/BYPASS 판정만 헤더에 반영)
  l1_max_bytes: 67108864              # 기본 64 MiB
  l1_ttl_secs: 300
  l2_ttl_secs: 3600                   # valkey_url이 있을 때만 L2 사용
  max_cacheable_response_bytes: 262144
  cache_max_temperature: 0.0
  guard_policy_version: v1
  semantic:                           # 선택. L3 시맨틱 캐시(`ml-onnx` 빌드 + valkey_url 필요)
    onnxruntime_lib: /usr/lib/libonnxruntime.so
    model_path: /models/e5-small-int8.onnx
    tokenizer_path: /models/e5-tokenizer.json
    query_prefix: "query: "           # E5 계열
    similarity_threshold: 0.94        # 기본값들: l3_ttl_secs 3600, max_entries 10000, embed_timeout_ms 100
audit_log: /var/log/nopsy/audit.ndjson    # 선택. "-"는 stdout
guardrail_ml:                         # 선택. `--features ml-onnx` 빌드 필요
  onnxruntime_lib: /usr/lib/libonnxruntime.so
  model_path: /models/injection-int8.onnx
  tokenizer_path: /models/tokenizer.json
  timeout_ms: 50                      # 기본값들: threshold 0.5, threads 2, queue 32, fail_closed true
```

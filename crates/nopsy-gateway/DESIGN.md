# nopsy-gateway DESIGN

OpenAI·Cohere Rerank·Ollama 호환 인그레스 프록시. 계약·스키마는 [ARCHITECTURE.md](../../ARCHITECTURE.md) §1, §3.1~§3.9를 따르며 여기서는 내부 구조만 기록한다. `guardrail`·`media`는 [nopsy-guardrail](../nopsy-guardrail/DESIGN.md), `cache`는 [nopsy-cache](../nopsy-cache/DESIGN.md), `catalog`·`endpoints`·`affinity`·`health`·`health_router`·`valkey_sync`는 [nopsy-route](../nopsy-route/DESIGN.md)를 주입한다. 공유 crate 추출은 [ROADMAP.md](../../ROADMAP.md) M10. 인증·쿼터·메트릭·감사는 이 crate에 남긴다. `aura + nopsy` 홉 와이어는 ARCHITECTURE §3.13. 홉 키 `vault_roundtrip: false`이면 Vault 가명화·복원과 ML 분류를 하지 않고 검사·차단만 한다.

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
| `catalog` | [nopsy-route](../nopsy-route/DESIGN.md) 재노출. `CatalogRouter` |
| `endpoints` | [nopsy-route](../nopsy-route/DESIGN.md) 재노출. `StaticEndpointRouter` |
| `health` | [nopsy-route](../nopsy-route/DESIGN.md) 재노출. `HealthTable` |
| `affinity` | [nopsy-route](../nopsy-route/DESIGN.md) 재노출 |
| `health_router` | [nopsy-route](../nopsy-route/DESIGN.md) 재노출. `HealthAwareEndpointRouter` |
| `error` | `ApiError` → OpenAI 형식 오류 JSON(`error.type/code/message`) |
| `handlers` | 5개 경로 핸들러. 인증 → 파싱 → `ModelRouter` → 태스크·모달리티 검사 → 가드레일 → 엔드포인트 선택 → 프록시 |
| `proxy` | 업스트림 호출·SSE 중계, 응답 헤더(`x-nopsy-*`) 부착. 출력 가드(`OutputCtx`)가 있으면 비스트리밍은 본문 검사 후 헤더 확정, SSE는 `guard_stream` → `tap` 순으로 감싼다 |
| `cache` | [nopsy-cache](../nopsy-cache/DESIGN.md) 재노출. 조회는 `admit` 뒤, 적재는 `relay_settled`에서 한다 |
| `audit` | `AuditRecord`(ID·열거형·수치·스캐너 이름만, 원문·시크릿·이미지 없음)와 `AuditSink`(`WriterAudit` NDJSON stdout/파일, `MemoryAudit`). `AuditCtx`는 `prepare`에서 `Obs`에 붙고 요청 종료(정상·거절·끊김) 시 `Obs::record`가 한 번 기록한다. 출력 판정은 `SharedAction`(최댓값 병합)으로 응답 경로에서 전달 |
| `media` | [nopsy-guardrail](../nopsy-guardrail/DESIGN.md) 재노출. `MediaError` → `ApiError` 매핑은 `error` |
| `guardrail` | [nopsy-guardrail](../nopsy-guardrail/DESIGN.md) 재노출 |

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

가드레일 엔진·스캐너·Vault·SSE 필터의 내부 설계는 [nopsy-guardrail DESIGN](../nopsy-guardrail/DESIGN.md)이 정본이다. 이 crate는 `prepare`에서 `check_input`을 호출하고, 키의 `vault_roundtrip`을 `CanonicalRequest`에 실으며, 입력 `BLOCKED`를 `400 input_policy_violation`으로 매핑한다. 비스트리밍은 본문 검사 후 `x-nopsy-guardrail-action`에 입력·출력 판정을 병합하고, SSE는 헤더가 먼저 나가므로 입력 판정만 반영한다.

## Exact 캐시 (M4.1)

캐시 정책·저장·적재의 내부 설계는 [nopsy-cache DESIGN](../nopsy-cache/DESIGN.md)이 정본이다. 이 crate는 `prepare`(라우팅·가드레일) → `admit`(쿼터) → `cache::policy::decide` 순으로 조회하고, 적중이면 `cache_hit`로 토큰을 환불한다. 판정은 캐시 미설정이어도 수행해 헤더에 `MISS` 또는 `BYPASS`를 반영한다. 적재는 `relay_settled`가 `CacheWrite`를 받아 수행한다. 키/우회 규칙은 ARCHITECTURE §3.3이다. `aura + nopsy` 홉의 `Cache-Control: no-store`는 chat·embeddings 모두 BYPASS다(§3.13).

## L3 시맨틱 캐시 (M4.2)

L3 조회·적재·임베딩은 [nopsy-cache DESIGN](../nopsy-cache/DESIGN.md)이 정본이다. 실모델 검증은 `NOPSY_TEST_EMBED_MODEL`·`NOPSY_TEST_EMBED_TOKENIZER`·`ORT_DYLIB_PATH`로 `--ignored` 실행한다.

## ML 분류기와 감사 로그 (M3.2)

ML 분류기 예산·ONNX 추론은 [nopsy-guardrail DESIGN](../nopsy-guardrail/DESIGN.md)이 정본이다. `guardrail_ml`이 있는데 feature가 없거나 모델을 읽지 못하면 이 게이트웨이 기동이 실패한다. 감사: `audit_log`(`-`=stdout 또는 파일 경로)를 설정하면 요청당 한 줄 NDJSON을 쓴다. 입력 차단(`400`)도 기록된다. `x-nopsy-guardrail-action` 헤더는 비스트리밍이면 입력·출력 판정을 병합하고, SSE는 헤더가 먼저 나가므로 입력 판정만 담으며 출력 판정은 `AuditRecord.guardrail.output_action`과 `nopsy_guardrail_actions_total{stage="output"}`에만 남는다.

## 미디어 검증 (M3.3)

이미지·원격 URL·오디오 검증의 내부 설계는 [nopsy-guardrail DESIGN](../nopsy-guardrail/DESIGN.md)이 정본이다. 이 crate는 라우팅 뒤·가드레일 앞에서 `validate_images`를 호출하고 `MediaError`를 OpenAI 형식 `ApiError`로 매핑한다. 오디오 업로드 본문 상한은 `max_audio_upload_bytes`이며, JSON 라우트 상한은 `max_json_body_bytes`(기본 64 MiB)다.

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

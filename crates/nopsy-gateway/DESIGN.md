# nopsy-gateway DESIGN

OpenAI·Cohere Rerank·Ollama 호환 인그레스 프록시. 계약·스키마는 [ARCHITECTURE.md](../../ARCHITECTURE.md) §1, §3.1~§3.9를 따르며 여기서는 내부 구조만 기록한다.

## 모듈 (M1.1 기준)

| 모듈 | 책임 |
|------|------|
| `state` | `AppState` — trait 객체(`KeyStore`, `ModelRouter`, `EndpointRouter`, `GuardrailEngine`)와 `reqwest::Client` 보관 |
| `keystore` | `StaticKeyStore` — `Bearer nopsy_<key_id>_<secret>` 검증(SHA-256 상수시간 비교). `ArcSwap` 테이블 + `replace()`로 무중단 교체 |
| `reload` | `watch_file` — `notify`로 부모 디렉터리를 감시해(K8s Secret/ConfigMap 심볼릭 링크 교체 대응) 변경 시 콜백 호출. 파싱 실패 시 기존 테이블 유지. `keys.yaml`, M2.3 카탈로그가 공유 |
| `ollama` | Ollama ↔ OpenAI 순수 변환기와 `SseToNdjson`(청크 경계 버퍼링). 요청은 진입 시 OpenAI 형태로 변환되어 이후 파이프라인을 공유 |
| `estimator` | `ApproxTokenEstimator` — 텍스트 UTF-8 바이트/3(올림, 보수적), 이미지당 고정 `5350`토큰(`4194304px/784`, 헤더 기반 정밀화는 M3.3), 오디오 바이트/160(≈25tok/s, 최저 4 kB/s 가정), embedding·rerank는 입력 문자열 합 |
| `metrics` | `Metrics` — `prometheus` 레지스트리와 §3.8 메트릭 전부. `Obs`(요청 관측 핸들)는 핸들러 시작 시 `unknown` 라벨로 만들어지고 인증·라우팅 단계에서 `tenant_id`·`model`이 채워지며, 승인 후 `Settlement`로 이동해 종료 시(정상·오류·끊김) 요청 수·지연·토큰을 한 번만 기록한다. 거절(4xx/5xx)은 핸들러 바깥에서 `Obs::reject`. `key_id`는 라벨로 쓰지 않는다 |
| `quota` | `ValkeyQuotaLimiter` — acquire/settle 두 Lua 스크립트. `Settlement`(RAII)이 종료 경로(정상·비정상·클라이언트 끊김)를 모두 한 곳에서 정산 |
| `catalog` | `CatalogRouter` — 실제 모델 카탈로그 기반 `ModelRouter`(가상 모델은 M2.3) |
| `endpoints` | `StaticEndpointRouter` — 모델별 정적 엔드포인트 라운드로빈(헬스 인식은 M2.2) |
| `error` | `ApiError` → OpenAI 형식 오류 JSON(`error.type/code/message`) |
| `handlers` | 5개 경로 핸들러. 인증 → 파싱 → `ModelRouter` → 태스크·모달리티 검사 → 가드레일 → 엔드포인트 선택 → 프록시 |
| `proxy` | 업스트림 호출·SSE 패스스루, 응답 헤더(`x-nopsy-*`) 부착 |

## 요청 흐름과 결정

1. 인증 실패 `401`, `allowed_models`에 없는 이름 `403`, 미등록 모델 `404`.
2. 경로 태스크와 모델 `task` 불일치, 미허용 모달리티는 업스트림 호출 전에 `400 unsupported_task_or_modality`.
3. 업스트림 본문의 `model`은 `ModelRouter`가 고른 실제 모델명으로 치환한다. `chat`의 `stream: true`에는 `stream_options.include_usage = true`를 강제한다(기존 `stream_options` 필드는 보존).
4. STT는 `multipart`를 필드 단위로 읽어 `model`을 치환한 뒤 재구성하여 전달한다. 본문 상한은 `max_audio_upload_bytes`(기본 25 MiB). 포맷 검증은 M3.3.
5. **쿼터**: 라우팅 검증을 통과한 요청만 `acquire`한다(잘못된 요청이 쿼터를 소모하지 않음). Lua는 일 예산 → inflight(만료 리스 수거 후 `ZCARD`) → RPM → TPM 순으로 **검사만 먼저** 하고 모두 통과했을 때만 증가시킨다(부분 증가 없음). 거절은 `429` + `code`(`rpm_limit`·`tpm_limit`·`inflight_limit`·`daily_budget_exceeded`), Valkey 장애는 fail-closed `503`. 정산은 `usage`가 있으면 `(prompt+completion) − 선차감`만큼 TPM을 보정하고 `nopsy:usage:*`를 `HINCRBY`, 캐시 적중이면 선차감을 환불하고 `requests`·`cache_hits`만 올린다. 비정상 종료(`usage = None`)는 리스만 반납한다. 업스트림 응답에 `usage`가 없으면(STT 등) 선차감 추정치를 `prompt_tokens`로 정산한다.
6. **메트릭**: `metrics_listener`(별도 포트, `metrics_listen` 설정)의 `/metrics`만 노출하고 공개 라우터에는 `/metrics` 경로가 없다. 인증 전 거절은 `tenant_id="unknown"`, 모델 해석 전 거절은 `model="unknown"`으로 기록해 클라이언트 입력이 라벨 카디널리티를 키우지 않게 한다.
7. SSE는 청크를 가공 없이 그대로 중계한다(M3의 가드레일이 중간에 끼워진다).

## Commands

```bash
cargo test -p nopsy-gateway                 # 단위 + Mock vllm 통합 테스트 (외부 데몬 불필요)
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
internal_ollama:                      # 선택. 무인증 내부 Ollama 포트 → 기본 키 매핑
  listen: 127.0.0.1:11434
  default_key_id: vk_internal
endpoints:                            # M2.2 이후 telemetry 기반 라우팅으로 대체
  exaone: ["http://vllm-exaone:8000"]
```

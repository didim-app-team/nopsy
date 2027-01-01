# nopsy-cache DESIGN

응답 캐시 정책·Exact/시맨틱 저장 라이브러리. 계약·스키마는 [ARCHITECTURE.md](../../ARCHITECTURE.md) §1.5·§3.3. 추출 일정은 [ROADMAP.md](../../ROADMAP.md) M10.

**현황:** 폴더와 이 문서만 있다. 구현·테스트는 아직 `crates/nopsy-gateway`의 `cache` 모듈이다. 첫 코드가 들어오기 전에는 `## Commands`를 두지 않는다.

소비자는 `nopsy-gateway`와 Aura LLM Gateway다. 쿼터 환불·메트릭·감사 기록은 소비자에 남긴다. 기본 저장은 메모리+정책이다. `valkey`는 L2, `ml-onnx`는 L3 임베딩을 연다. Aura는 `valkey`만 켜고 `ml-onnx`·L3는 켜지 않는다.

## 모듈 (추출 후)

| 모듈 | 책임 |
|------|------|
| `policy` | BYPASS 판정·`namespace_hash`·키 정규화. 키/우회 규칙의 형태는 ARCHITECTURE §3.3 |
| `store` | `TieredCache`: L1 `moka` + L2 `CacheStore`(`MemoryCache` / `valkey` feature의 `ValkeyCache`) |
| `record` | 비스트리밍 JSON·SSE 기록기. 정상 완결·크기·출력 가드 `ALLOW` 확인 후 적재, SSE 리플레이 |
| `semantic` | L3 조회·적재. `InMemoryVectorStore` 평면 코사인 |
| `onnx_embed` | `ml-onnx` feature의 `OrtEmbedder` |

## 설계 결정

- trait 정본은 `nopsy-common`의 `CacheStore`·`VectorStore`·`Embedder`다.
- `policy`는 `VirtualKey`를 받지 않는다. 입력은 `CacheSubject { tenant_id, guard_policy_id, semantic_cache_enabled }`, `http::HeaderMap` 또는 호출자가 파싱한 `no_cache`, `CanonicalRequest`, 가드레일 판정, 폴백 횟수, 캐시 키에 쓸 모델 이름이다. `HashMap<String, String>`은 다중 `Cache-Control`을 깨므로 쓰지 않는다.
- `record`의 출력 판정은 이 crate의 공유 액션 타입으로 받고, `nopsy-gateway`의 `audit::SharedAction`에 의존하지 않는다. `record_stream`의 스트림 오류는 `reqwest`에 묶지 않고 제네릭으로 둔다.
- `CacheSettings` 기본값은 `serde_yaml` 파싱 없이 둔다. YAML 로드는 소비자 몫이다.
- L2 장애는 Miss로 두고 요청을 막지 않는다.
- `Cache-Control: no-cache`·`no-store`는 BYPASS다. `aura + nopsy` 홉은 Aura가 `no-store`를 보낸다(ARCHITECTURE §3.13).
- 정책 프로파일은 `nopsy`와 `aura`다. `nopsy`는 ARCHITECTURE §3.3이다. `aura`는 현행 Aura exact-match 전부다. `temperature` 생략도 캐시하고, `length`만 저장하지 않으며(`tool_calls` 저장), Fallback 응답도 저장하고, 키에 `stream`을 넣지 않으며, 모델은 해석된 실제 이름이다. 규칙 표의 정본은 §3.13이다.
- 소비자는 `nopsy_common::CacheStore`를 직접 구현해 `TieredCache`에 넣을 수 있다. Aura 다중 레플리카 SoR는 Valkey다.
- Aura 다중 레플리카 L2는 Aura 클러스터 Valkey다. Nopsy Valkey와 공유하지 않는다.
- 현행 Exact·L3 동작의 상세는 추출이 끝날 때까지 [nopsy-gateway DESIGN](../nopsy-gateway/DESIGN.md)의 Exact·L3 절이 정본이다. 추출 뒤 그 절을 이 문서로 옮긴다.

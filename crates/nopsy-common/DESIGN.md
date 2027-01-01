# nopsy-common DESIGN

컴포넌트 간 공유 도메인 타입과 플러그인 trait만 담는 라이브러리 크레이트다. I/O·런타임 의존성(`tokio`, `axum`, `reqwest`)을 두지 않는다. 스키마 형태의 정본은 [ARCHITECTURE.md](../../ARCHITECTURE.md) §3이며, 여기서는 Rust 표현 방식만 기록한다.

## 모듈

| 모듈 | 내용 |
|------|------|
| `model` | `Task`, `Modality`, `ModelSpec`, `MmLimits` — `models.yaml`(§3.7) 항목과 1:1 serde 매핑 |
| `request` | `Protocol`, `CanonicalRequest` — 인그레스 프로토콜과 무관한 내부 정규화 요청 |
| `key` | `VirtualKey` — `keys.yaml`(§3.2) 항목. `vault_roundtrip` 생략 시 `true` |
| `health` | `NpuEndpointHealthSnapshot`와 `classify`/`RecoveryMachine`(§1.6·§3.5). `health==1`은 BUSY를 포함해 차단하지 않고, `P10`은 ATOM 스로틀·CR13은 고온일 때만 감쇠 |
| `traits` | `KeyStore`, `TokenEstimator`, `QuotaLimiter`, `ModelRouter`, `EndpointRouter`, `GuardrailEngine`, `CacheStore` |

## 설계 결정

- **`CanonicalRequest.body`는 OpenAI 형태 JSON**이다. STT는 파일 바이트를 제외한 텍스트 필드(`model`, `prompt` 등)만 담는다. Ollama 어댑터는 진입 시 OpenAI 형태로 변환하므로 이후 파이프라인(가드레일·캐시·라우팅)은 한 가지 형태만 다룬다.
- **`input_modalities`는 어댑터가 채운다.** JSON 안의 `image_url`/`input_audio` 파트를 재귀 탐지하고, STT 경로는 `audio`를 고정으로 넣는다. `text`는 항상 허용으로 간주해 검사 대상에서 뺀다.
- **trait은 `async-trait`로 dyn 호환을 유지한다.** `gateway`가 `Arc<dyn Trait>`로 Fake/실구현을 주입해 테스트한다.
- **계획 (M10)**: trait 정본은 이 crate에 남긴다. `GuardrailEngine`·`CacheStore` 구현은 `nopsy-guardrail`·`nopsy-cache`가 갖는다. `ModelRouter`·`EndpointRouter`의 Nopsy 구현은 `nopsy-route`다. Aura는 같은 trait을 직접 구현한다. `Resolution`·`Endpoint`는 공급자 메타를 담도록 넓히지 않는다. 이 crate는 계속 I/O를 두지 않는다.

## Commands

```bash
cargo test -p nopsy-common
```

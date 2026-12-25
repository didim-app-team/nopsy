# Nopsy

Rebellions NPU(`vllm-rbln`) 위에서 동작하는 Rust LLMOps 스택: LLM Gateway(인증·쿼터·가드레일·캐시·라우팅), NPU 텔레메트리, `NopsyModel` Kubernetes Operator, 관리 API·콘솔(`nopsy-admin` + `frontend/`).

- 계약·인터페이스: [ARCHITECTURE.md](ARCHITECTURE.md)
- 일정·검증 기준: [ROADMAP.md](ROADMAP.md)
- 컴포넌트 설계와 명령: `crates/*/DESIGN.md`, [frontend/DESIGN.md](frontend/DESIGN.md)

## Quickstart (로컬)

```bash
cargo test --workspace                      # 외부 데몬 없이 단위·Mock 통합 테스트
(cd frontend && npm ci && npm test)         # 관리 콘솔 컴포넌트 테스트

docker compose -f docker-compose.test.yml up -d --wait
NOPSY_TEST_VALKEY_URL=redis://127.0.0.1:6390 cargo test --workspace -- --ignored   # Valkey 통합 테스트
docker compose -f docker-compose.test.yml down
```

게이트웨이 실행: [crates/nopsy-gateway/DESIGN.md](crates/nopsy-gateway/DESIGN.md) `## Commands`.
관리 API·콘솔 실행: [crates/nopsy-admin/DESIGN.md](crates/nopsy-admin/DESIGN.md), [frontend/DESIGN.md](frontend/DESIGN.md).

## 배포

Kubernetes 배포(operator·gateway·telemetry·admin·Valkey, 모델 샘플)와 로컬 스모크는 [deploy/SETUP.md](deploy/SETUP.md).

```bash
deploy/smoke/smoke.sh        # Mock 서빙·K8s → gateway·admin 컨테이너 → 사용량 조회·키 발급·인증 (Docker 필요)
```

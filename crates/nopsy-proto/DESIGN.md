# nopsy-proto DESIGN

벤더링한 gRPC 스키마와 `tonic`/`prost` 생성 코드를 버전 관리하는 크레이트. 로직은 없다.

| 파일 | 출처 | 용도 |
|------|------|------|
| `proto/rbln_services.proto` | `rebel-mskim/rbln-metrics-exporter` `ef4e65b` (파일 헤더에 기록) | RSMD(`rblnservices.RBLNServices`) 클라이언트 및 테스트용 Mock 서버 |
| `proto/podresources.proto` | Kubelet PodResources v1 부분집합 (`List`만) | 디바이스 → Pod 매핑 |

- `build.rs`는 `protoc-bin-vendored`로 시스템 `protoc` 없이 빌드한다.
- RSMD proto 갱신 시: 파일과 헤더의 커밋 해시를 함께 바꾸고, SDK 버전과 필드(`p_state`, `health`) 차이는 [ARCHITECTURE.md](../../ARCHITECTURE.md) §3.5 대체 규칙과 대조한다.

## Commands

```bash
cargo test -p nopsy-proto
```

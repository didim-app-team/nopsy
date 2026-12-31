# nopsy-telemetry DESIGN

노드별 DaemonSet. RSMD 장치 상태, Kubelet 디바이스 할당, vLLM `/metrics`를 결합해 **서빙 Pod(엔드포인트) 단위** `NpuEndpointHealthSnapshot`을 만든다. 계약은 [ARCHITECTURE.md](../../ARCHITECTURE.md) §1.6, §3.5.

## 데이터 흐름

```
RSMD gRPC ──► DeviceSource ─┐
Kubelet PodResources ─► AllocationSource ─┼─► Collector ─► [NpuEndpointHealthSnapshot] ─► Exporter(/metrics)
Pod 메타(라벨·IP·Ready) ─► PodMetaSource ─┤                                           └► (M2.2) Valkey 발행
vLLM /metrics ─► VllmSource ─┘
```

| 모듈 | 책임 |
|------|------|
| `rsmd` | `DeviceSource` trait, `RsmdSource`(tonic 클라이언트). `getServiceableDeviceList`+`getTotalInfo`를 조인해 장치별 판독값을 만들고, 장치마다 `getEventInfo` 스트림을 백그라운드로 구독해 이벤트 버퍼에 쌓는다(끊기면 1s 후 재구독). 이전에 본 장치가 목록에서 사라지면 `not_found`로 보고 |
| `podres` | `AllocationSource` trait, `KubeletPodResources`(UDS `kubelet.sock`), `StaticAllocations`(비-K8s 폴백). Device Plugin(`rebellions.ai/npu` device_ids)과 DRA(`dynamic_resources[].claim_resources[].cdi_devices[].name`의 `=` 뒤 값)를 모두 해석 |
| `pods` | `PodMetaSource` trait(네임스페이스·이름·IP·라벨·Ready), `StaticPodMeta` |
| `kube_pods` | `KubePodMeta` — `spec.nodeName=<node_name>` + 라벨 `nopsy.ai/model` 필드·라벨 셀렉터로 이 노드의 서빙 Pod만 조회(IP 없는 Pod 제외, 삭제 중이거나 `Ready≠True`면 `ready:false`). `static_pods`를 생략하면 기본 구현. DaemonSet ServiceAccount에 `pods list` 권한 필요(`deploy/k8s/base/telemetry`) |
| `vllm` | Prometheus 텍스트 파서와 `VllmSource`(`HttpVllmSource`). `vllm:num_requests_waiting`, `vllm:kv_cache_usage_perc`(구 `gpu_cache_usage_perc`) — 후자는 0..1 비율이라 ×100 |
| `collector` | 위 소스를 결합. Ready이고 `nopsy.ai/model` 라벨이 있는 Pod만 엔드포인트로 취급(`endpoint_id` = Pod 이름; 라벨 `nopsy.ai/role`·`nopsy.ai/model-impl`·`nopsy.ai/port`(기본 `8000`)). 할당 ID를 RSMD 판독값과 `uuid`/`name`으로 매칭(없으면 `not_found` 장치 합성), 최근 `30s` 이벤트를 `last_fault_event`에 반영, `classify`(즉시 판정) → 엔드포인트별 `RecoveryMachine` 순으로 `routing_state`를 확정 |
| `publisher` | `SnapshotSink`/`ValkeySink` — `nopsy:health:endpoint:{id}`에 `SET EX 30`, 이전 주기 대비 `CIRCUIT_OPEN`으로 새로 전이한 엔드포인트는 스냅샷 쓰기 **전에** `nopsy:events:circuit`으로 `CircuitEvent` 발행 |
| `config` | `telemetry.yaml`(`node_name`[환경변수 `NODE_NAME`이 있으면 덮어씀], `rsmd_endpoint`, `valkey_url`, `interval_secs`, `static_pods` 등) |
| `exporter` | Prometheus 게이지(`rbln_npu_*` 장치별, `nopsy_endpoint_*` 엔드포인트별)와 `/metrics` 라우터. 스냅샷 갱신 시 사라진 시계열은 제거 |

## 결정

- 판정 로직(`classify`, `RecoveryMachine`)과 스냅샷 스키마는 `gateway`와 공유하므로 `nopsy-common::health`에 있다. `classify`는 장치 목록·큐 대기·설정과 함께 제품명(`npu_product`)을 받는다.
- 장치 → 제품명은 `dev_id` 매핑 테이블(기본값은 `rbln-metrics-exporter`의 `1220/1221→RBLN-CA22`, `1250→RBLN-CA25` 등, 설정으로 확장; Rebel100 값은 실장비 확인 전 `unknown`).
- 메모리는 RSMD가 GB 단위 `float`이므로 `GiB`로 간주해 바이트로 환산한다.
- vLLM `/metrics` 조회 실패는 하드웨어 문제가 아니므로 큐·KV 값을 `0`으로 두고 경고만 남긴다(Not Ready Pod는 애초에 게시하지 않음).

## Commands

```bash
cargo test -p nopsy-telemetry       # Mock RSMD(tonic) + Mock PodResources(UDS) 포함, 외부 데몬 불필요
cargo run -p nopsy-telemetry -- --config telemetry.yaml
```

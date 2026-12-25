# nopsy-operator

`NopsyModel` CR → 서빙 리소스 렌더링·조정. 계약은 [ARCHITECTURE.md](../../ARCHITECTURE.md) §1.10, §3.6, §3.10이며 여기서는 내부 구조만 기록한다.

## 모듈

| 모듈 | 책임 |
|------|------|
| `crd` | `NopsyModel`(`nopsy.ai/v1alpha1`, Namespaced) spec/status 타입(`kube::CustomResource` + `schemars`). `crdgen` 서브커맨드가 CRD YAML을 출력한다 |
| `validate` | 순수 함수 검증(제품×`modelImpl`×태스크×KV 규칙). 위반 사유 목록을 모두 반환한다(`phase: Invalid`의 `message`) |
| `args` | 검증된 spec → `vllm serve` 인자·환경변수. **Warm-up `Job`과 `Deployment`가 같은 결과를 쓴다**(인자 동일성) |
| `render` | 순수 함수 렌더러: `ResourceClaimTemplate`·PVC·Warm-up `Job`·`Deployment`·`Service`·카탈로그 항목. K8s 호출 없음 |
| `hash` | `observedSpecHash = SHA256(image ‖ source ‖ npu ‖ engine ‖ task)` |
| `controller` (M5.2) | 조정 루프: PVC → Warm-up → Deployment → 카탈로그 `ConfigMap` → status |

## 서빙 인자 매핑 (`vllm-rbln 0.12.1` 문서 기준)

| spec | 인자 |
|------|------|
| `source.hfId` | `vllm serve <hfId>` (+ `--revision <revision>`) |
| `servedModelName` | `--served-model-name` |
| `engine.modelImpl` | `--model-impl transformers\|vllm` (`auto` 금지) |
| `maxModelLen`·`blockSize`·`maxNumBatchedTokens`·`maxNumSeqs` | `--max-model-len`·`--block-size`·`--max-num-batched-tokens`·`--max-num-seqs` |
| ATOM·CR13(transformers) 장치 수 | `--rbln-num-devices-per-local-rank` = `devicesPerReplica`(ATOM) / `1`(CR13) |
| `parallelism` (CR13+vllm) | `--tensor-parallel-size`·`--pipeline-parallel-size`·`--data-parallel-size` (1 초과일 때만) |
| `task: embedding\|rerank` | `--runner pooling` |
| `kvCache.prefixCaching` | `--enable-prefix-caching` + (`subBlockSize` → `--rbln-sub-block-size`, `prefixMatchUnit` → `--prefix-match-unit`) |
| `kvCache.dtype: fp8` | `--kv-cache-dtype fp8` |
| `kvCache.gpuMemoryUtilization` | `--gpu-memory-utilization` |
| `offload.tier: cpu\|rds` | `--kv-transfer-config {"kv_connector":"RBLNLMCacheConnectorV1","kv_role":"kv_both"}` + 환경변수(`LMCACHE_*`) |
| `extraArgs` | 그대로 뒤에 덧붙임 |

환경변수: `VLLM_CACHE_ROOT=/cache/vllm`, `HF_HOME=/cache/hf`(둘 다 RWX 컴파일 캐시 PVC `/cache`). LMCache는 `cpu`: `LMCACHE_LOCAL_CPU=true`·`LMCACHE_MAX_LOCAL_CPU_SIZE=<cpuMaxGb>`, `rds`: `LMCACHE_LOCAL_CPU=false`·`LMCACHE_STORAGE_PLUGINS=RDSBackend`·`LMCACHE_EXTRA_CONFIG={"rds_max_chunks":..,"rds_buffer_size":..}`.

## 리소스 이름·라벨

`<cr>` = CR 이름. `ResourceClaimTemplate` `<cr>-npu`, PVC `<cr>-compile-cache`, `Deployment`·`Service` `<cr>`, Warm-up `Job` `<cr>-warmup-<hash8>`(spec가 바뀌면 새 `Job`). 모든 리소스에 `app.kubernetes.io/managed-by=nopsy-operator`, `nopsy.ai/model=<servedModelName>`, Pod에는 `nopsy.ai/role=agg`. Warm-up `Job` Pod에는 `nopsy.ai/model`을 붙이지 않는다(telemetry·`Service`가 워밍업 Pod를 서빙 엔드포인트로 오인하지 않도록 `nopsy.ai/role=warmup`).

## 조정 루프 (M5.2)

| 모듈 | 책임 |
|------|------|
| `plan` | 순수 함수. 관측(`Observed`: 현재 해시 Warm-up Job 상태, Deployment 해시·Ready) → 단계 목록 + `status`. 같은 해시 서빙 중이면 `Deployment`만 재적용(레플리카 변경, Warm-up 없음), 새 해시면 Warm-up 시작 → 진행 중 대기 → 성공 시 롤아웃, 실패 시 `Degraded`(기존 Deployment 불변) |
| `catalog` | 순수 함수. 네임스페이스의 모든 CR로 `models.yaml`을 집계. 현재 스펙이 `Ready`로 서빙 중일 때만 항목 갱신, 롤아웃·Warm-up 실패 중에는 직전 항목 유지, CR이 사라지면 제거 |
| `controller` | `kube` I/O: Server-Side Apply(`nopsy-operator` manager), Job/Deployment 관측, `status` 병합 패치, 카탈로그 ConfigMap(`nopsy-model-catalog`) 적용, `Ready` 후 이전 해시 Warm-up Job 삭제. finalizer `nopsy.ai/finalizer`(삭제 시 카탈로그에서만 제거, PVC는 ownerRef가 없어 보존) |

- 단계 순서: ResourceClaimTemplate → PVC → Service → (Warm-up Job \| Deployment) → `status` → 카탈로그. 검증 실패 CR은 아무 리소스도 만들지 않고 `phase: Invalid`와 모든 위반 사유를 기록한다.
- 재조정 간격: `Ready` 300s, 그 외 10s. 소유한 `Deployment`·`Job` 변경도 재조정을 유발한다.
- 카탈로그 ConfigMap은 CR과 **같은 네임스페이스**에 하나(`models.yaml` = 게이트웨이 `ModelSpec` 목록)이며 게이트웨이를 같은 네임스페이스에 두고 마운트한다(`deploy/SETUP.md`).
- Job 상태: `status.succeeded>0` → 성공, `Failed=True` 조건 → 실패, 그 외 진행 중. Deployment Ready는 `min(readyReplicas, updatedReplicas)`.
- rustls: `kube`의 `ring` feature로 암호 제공자를 고정한다(미지정 시 런타임 패닉).

## P/D 분리 (M6.1)

`spec.disaggregation`이 있으면 `render`는 역할별 **유닛**(`Unit`: ResourceClaimTemplate·Warm-up Job·Deployment)을 `prefill`·`decode` 두 개 만들고, 공통으로 PVC(컴파일 캐시 공유)와 라우터 리소스(`router` 모듈: EPP ServiceAccount·Role·RoleBinding·ConfigMap·Deployment·Service, `InferencePool`, Gateway, HTTPRoute, `istio` 클래스면 EPP `DestinationRule`)를 만든다. 서빙 `Service`는 만들지 않는다(진입점은 Gateway → `InferencePool`).

- 이름: `<cr>-prefill`·`<cr>-decode`(Deployment), `<cr>-<role>-npu`(claim), `<cr>-<role>-warmup-<h8>`. Pod에 `nopsy.ai/role`·`llm-d.ai/role`=`prefill|decode`(telemetry `serving_role`·EPP 필터 입력).
- 인자(`args::serve_role`): 두 역할이 모델·`block-size`·dtype·`--speculative-config`·`--served-model-name` 등 공통 플래그를 동일하게 갖고(extraArgs로 덮어쓰기 거절), 역할별로 병렬화(prefill PP / decode DP+`--enable-expert-parallel`)·`maxNumSeqs`·포트(prefill 8000, decode vLLM 8200 + 8000은 routing sidecar)·`kv-transfer-config`(`RblnNixlConnector`, `kv_buffer_device: rbln`)가 갈린다. LMCache(`offload.tier != none`)는 prefill에만 `MultiConnector`로 결합하고 decode에는 LMCache 환경·`gpu-memory-utilization` 기본값을 주지 않는다.
- DRA: 역할 claim에 NPU와 dranet RoCE NIC(`deviceClassName dranet`, `dra.net/rdma == true`) 요청 + NUMA `matchAttribute`.
- 검증(`validate_disaggregation`): CR13+vllm+task chat만, 최상위 병렬화·`maxNumSeqs`·`replicas`는 비움(역할별로 지정), `blockSize` 필수, prefill `maxNumSeqs >= pipeline`, PP·DP 배타, decode DP는 `maxNumBatchedTokens % maxNumSeqs == 0`, `expertParallel`은 decode에서 `data > 1`일 때만, 라우터 이미지 필수.
- 해시: `replicas`는 제외하고 `disaggregation` 전체를 포함 → 레플리카 변경은 Warm-up 없이 반영.
- 조정: 역할마다 `plan`을 따로 돌려 Warm-up→롤아웃을 독립 진행하고 `plan::merge`로 status를 합친다(최악 단계 대표, `readyReplicas`는 역할 최소값). 라우터 리소스는 `DynamicObject` SSA로 적용한다. 카탈로그 항목에는 `pool_endpoint`(기본 `http://<cr>-gateway-istio.<ns>.svc.cluster.local:80`, `router.endpointUrl`로 재정의)가 들어가 게이트웨이가 풀을 논리 엔드포인트로 쓴다.
- 이미지 태그·EPP 플래그·플러그인 구성은 Rebellions `coding-assistant-stack` 기준 설계에서 가져온 **가정**이며 실제 클러스터에서 검증되지 않았다.

## 자동 배치 (M7)

`spec.placement.mode: auto`일 때만 동작한다(생략·`manual`은 기존 경로 그대로, 골든 불변).

| 모듈 | 책임 |
|------|------|
| `inventory` | 순수 함수. `ResourceSlice` 목록 + 제품 사양표 → 노드 → 카드 → 장치 재고. 카드는 `npu.rebellions.ai/sid`, 메모리는 `capacity["npu.rebellions.ai"].memory`(없으면 사양표). 할당 중인 장치는 `ResourceClaim.status.allocation`(`pool`=노드, `device`)으로 표시하고, 생성 claim의 라벨 `nopsy.ai/placement-instance=<ns>.<cr>`로 소유 모델을 안다. 사양표에 없는 제품·드라이버는 제외하고 경고 |
| `planner` | 순수 함수. `(제품, 모델 프로파일, 목표, 재고, 자기 인스턴스)` → 후보(순위). 그룹 크기는 2의 거듭제곱(ATOM RSD 1..32, CR13 `vllm` TP, CR13 `transformers` 1). 사양표 `allowCardSplit: false`(CA25 기본)면 카드당 장치 수의 배수만. 메모리 `가중치 + KV(maxModelLen × minConcurrentSeqs) ≤ 장치 메모리 × 그룹 × 0.9`. 카드 안 그룹은 best-fit(일부 쓰인 카드 먼저), 카드를 넘는 그룹은 같은 노드의 빈 카드만. 순위: `throughput` = replica 많은 순 → 작은 그룹 → 남는 빈 카드 많은 순, `latency` = 카드 안 그룹 우선 → 큰 그룹 → replica → 빈 카드 |
| `placement` | 순수 함수. 후보 → 유효 spec(`devicesPerReplica`·`replicas`·CR13 `tensor`)과 렌더 힌트(`Placed`: 카드 고정 CEL `sid in [...]`, 같은 카드 `matchAttribute`, 노드 `nodeAffinity`, 리비전 어노테이션, claim 라벨). Warm-up 실패 시 다음 후보(상한 3), 소진 시 `Degraded` |
| `verify` | 순수 함수. ① 할당 검증(실제 claim 장치가 계획 카드·노드·그룹 크기와 일치), ② 성적표(vLLM `/metrics`의 KV 사용률·선점·실행 중 시퀀스·TTFT/ITL p95 + Warm-up 측정 → `Pass`/`Warn`/`Unknown`과 근거). 사용률 100%·KV 포화는 정상으로 보지 않는다 |
| `defrag` | 순수 함수. 대기 중인 `auto` 모델이 후보 없음일 때, 같은 노드의 이동 가능 모델 그룹을 다른 카드로 옮겨 카드를 비우는 최소 이동 계획. 안전장치: 비활성 스위치, 이동 수 상한, 이동 중 모델 1개, 이득(대기 모델이 배치 가능) 없으면 계획 없음 |
| `metrics` | operator `/metrics`(`NOPSY_OPERATOR_METRICS_ADDR`, 기본 `0.0.0.0:9090`): `nopsy_placement_*` 게이지 |

- 조정 흐름: `status.placement.specKey`(spec 지문)가 같고 후보가 있으면 재계획하지 않는다(흔들림 방지). 다르면 재고를 다시 읽어 계획한다. 후보가 없으면 `Pending` + 사유, 재고 변화를 기다리며 30s 후 재조정하고 `defrag`를 시도한다.
- `auto` Deployment는 `maxSurge 1, maxUnavailable 0`(새 Pod Ready 후 옛 Pod 제거, make-before-break). 카드 고정은 spec 해시에 넣지 않으므로 재배치는 Warm-up 없이 롤아웃만 일으킨다(컴파일 캐시 키에 장치 번호가 없다는 공식 문서 근거).
- 재배치 요청은 대상 CR의 어노테이션 `nopsy.ai/placement-move`(`{"revision":n,"cards":[...],"nodes":[...]}`)로 전달해 status 경쟁을 피한다. 대상 CR은 리비전이 커지면 핀을 채택하고 롤아웃이 끝나면 `moving`을 해제한다.
- Warm-up 측정: `task: chat`이면 Warm-up 스크립트가 서버 기동 후 짧은 스트리밍 요청 1회로 TTFB·전체 시간을 재서 종료 메시지(`/dev/termination-log`)에 `ttft_ms=… itl_ms=…`로 남긴다. operator는 Job Pod의 종료 메시지를 읽는다.

## 가정·한계

- Warm-up `Job`은 서빙과 같은 이미지·인자로 서버를 띄워 `/health`가 응답하면(= 컴파일·warm-up 완료) 서버를 종료하고 성공 종료한다.
- `audio_transcription`은 `vllm-rbln[audio]` 이미지를 요구하지만 operator는 이미지 내용을 검사하지 않는다(샘플은 `audio` 태그 이미지를 사용).
- `rds` 티어의 `/dev/rblnfs*`는 RCNS가 Pod에 제공한다고 가정하고 `initContainer`는 존재만 확인한다.

## Commands

```bash
cargo test -p nopsy-operator                      # 검증 테이블·렌더러 골든·CRD 일치·조정 루프(가짜 API 서버) (외부 의존 없음)
UPDATE_GOLDEN=1 cargo test -p nopsy-operator --test render golden   # 골든 갱신 후 git diff 검토
UPDATE_CRD=1 cargo test -p nopsy-operator --test crd                # CRD 매니페스트 갱신
cargo run -p nopsy-operator -- crdgen             # CRD YAML 출력
cargo run -p nopsy-operator -- run                # 컨트롤러 실행(현재 kubeconfig/in-cluster)
# 실제 API 서버 통합 테스트(kind, DRA·NPU 없음 → Warm-up Pod는 Pending):
kind create cluster --name nopsy-test --image kindest/node:v1.34.0
NOPSY_TEST_KUBE_CONTEXT=kind-nopsy-test cargo test -p nopsy-operator --test kind -- --include-ignored
```

골든 입력은 `deploy/k8s/base/samples/*.yaml`(태스크별 샘플 6종)과 `tests/fixtures/*.yaml`(RDS 등 테스트 전용)이다.

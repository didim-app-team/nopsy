# nopsy-operator

`NopsyModel` CR → 서빙 리소스 렌더링·조정. 계약은 [ARCHITECTURE.md](../../ARCHITECTURE.md) §1.10, §3.6, §3.10이며 여기서는 내부 구조만 기록한다.

## 모듈

| 모듈 | 책임 |
|------|------|
| `crd` | `NopsyModel`(`nopsy.ai/v1alpha1`, Namespaced) spec/status 타입(`kube::CustomResource` + `schemars`). `crdgen` 서브커맨드가 `NopsyModel`·`NopsyProfile` CRD YAML을 출력한다 |
| `profile`·`profile_controller` (M9) | `NopsyProfile` 검증, spare/drain 선택, 격리 Pod·claim 렌더, 세션 조정·TTL·drain 복구. 세션 이름은 `session`, Pod `<session>-pod`, claim `<session>-npu`. 사이드카는 `/profile`의 rank 경로 `.pb`를 8081에서 읽기 전용으로 제공한다 |
| `validate` | 순수 함수 검증(제품×`modelImpl`×태스크×KV 규칙·`extraArgs` 예약 플래그 중복 금지). 위반 사유 목록을 모두 반환한다(`phase: Invalid`의 `message`) |
| `args` | 검증된 spec → `vllm serve` 인자·환경변수. **Warm-up `Job`과 `Deployment`가 같은 결과를 쓴다**(인자 동일성) |
| `render` | 순수 함수 렌더러: `ResourceClaimTemplate`·PVC·Warm-up `Job`·`Deployment`·`Service`·카탈로그 항목. K8s 호출 없음 |
| `hash` | `observedSpecHash = SHA256(image ‖ source ‖ npu ‖ engine ‖ task)` |
| `controller` (M5.2) | 조정 루프: PVC → Warm-up → Deployment → 카탈로그 `ConfigMap` → status |
| `inventory`·`planner`·`placement`·`verify`·`defrag`·`metrics`·`auto` (M7) | 자동 배치: 재고 → 플래너 → 선택 → 검증·성적표 → 재배치. 아래 "자동 배치 (M7)" |

## 서빙 인자 매핑 (`vllm-rbln 0.12.1` 문서 기준)

| spec | 인자 |
|------|------|
| `source.hfId` | `vllm serve <hfId>` (+ `--revision <revision>`) |
| `servedModelName` | `--served-model-name` |
| `engine.modelImpl` | `--model-impl transformers\|vllm` (`auto` 금지) |
| `maxModelLen`·`blockSize`·`maxNumBatchedTokens`·`maxNumSeqs` | `--max-model-len`·`--block-size`·`--max-num-batched-tokens`·`--max-num-seqs` |
| ATOM·CR13(transformers) 장치 수 | `--rbln-num-devices-per-local-rank` = `devicesPerReplica`(ATOM) / `1`(CR13) |
| CR13+vllm 장치 수 | 플래그 없음(`transformers` 전용 옵션을 넣지 않음. DRA/CDI 할당 장치를 엔진이 고름) |
| `parallelism` (CR13+vllm) | `--tensor-parallel-size`·`--pipeline-parallel-size`·`--data-parallel-size` (1 초과일 때만) |
| `task: embedding\|rerank` | `--runner pooling` |
| `kvCache.prefixCaching` | `--enable-prefix-caching` + (`subBlockSize` → `--rbln-sub-block-size`, `prefixMatchUnit` → `--prefix-match-unit`) |
| `kvCache.dtype: fp8` | `--kv-cache-dtype fp8` |
| `kvCache.gpuMemoryUtilization` | `--gpu-memory-utilization` |
| `offload.tier: cpu\|rds` | `--kv-transfer-config {"kv_connector":"RBLNLMCacheConnectorV1","kv_role":"kv_both"}` + 환경변수(`LMCACHE_*`) |
| `extraArgs` | 그대로 뒤에 덧붙임(빈 토큰 및 전용 필드가 관리하는 플래그 중복 지정은 `validate`에서 거절) |

환경변수: `VLLM_CACHE_ROOT=/cache/vllm`, `HF_HOME=/cache/hf`(둘 다 RWX 컴파일 캐시 PVC `/cache`). LMCache는 `PYTHONHASHSEED=0`·`LMCACHE_CHUNK_SIZE=<blockSize>`와 함께 `cpu`: `LMCACHE_LOCAL_CPU=true`·`LMCACHE_MAX_LOCAL_CPU_SIZE=<cpuMaxGb>`, `rds`: `LMCACHE_LOCAL_CPU=false`·`LMCACHE_STORAGE_PLUGINS=RDSBackend`·`LMCACHE_EXTRA_CONFIG={"rds_max_chunks":..,"rds_buffer_size":..}`. P/D는 `VLLM_NIXL_SIDE_CHANNEL_HOST=$(POD_IP)`, 포트 prefill `5559`·decode `5659`.

컴파일 캐시 PVC `<cr>-compile-cache`는 항상 `accessModes: [ReadWriteMany]`이고 `storageClassName`은 `spec.compileCache.storageClassName`을 그대로 넣는다(생략 시 필드 없음 → 클러스터 기본 StorageClass). Warm-up `Job`·서빙 `Deployment`·프로파일 Pod는 이 PVC를 `/cache`에 읽기·쓰기로 마운트한다(`readOnly` 없음). 클러스터 RWX 제공 절차는 `deploy/SETUP.md`.

## 리소스 이름·라벨

`<cr>` = CR 이름. `ResourceClaimTemplate` `<cr>-npu`(자동 배치는 `<cr>-npu-<pin8>`), PVC `<cr>-compile-cache`, `Deployment`·`Service` `<cr>`, Warm-up `Job` `<cr>-warmup-<hash8>`(spec가 바뀌면 새 `Job`). 모든 리소스에 `app.kubernetes.io/managed-by=nopsy-operator`, `nopsy.ai/model=<servedModelName>`, Pod에는 `nopsy.ai/role=agg`. Warm-up `Job` Pod에는 `nopsy.ai/model`을 붙이지 않는다(telemetry·`Service`가 워밍업 Pod를 서빙 엔드포인트로 오인하지 않도록 `nopsy.ai/role=warmup`).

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
- DRA: 역할 claim에 NPU와 dranet RoCE NIC(`deviceClassName dranet`, `dra.net/rdma == true`) 요청 + NUMA `matchAttribute`. `nicsPerPod >= 2`이면 NIC에 `distinctAttribute: resource.kubernetes.io/pcieRoot`.
- 검증(`validate_disaggregation`): CR13+vllm+task chat만, 최상위 병렬화·`maxNumSeqs`·`replicas`는 비움(역할별로 지정), `blockSize` 필수, prefill `maxNumSeqs >= pipeline`, PP·DP 배타, decode DP는 `maxNumBatchedTokens % maxNumSeqs == 0`, `expertParallel`은 decode에서 `data > 1`일 때만, 라우터 이미지 필수.
- 해시: `replicas`는 제외하고 `disaggregation` 전체를 포함 → 레플리카 변경은 Warm-up 없이 반영.
- 조정: 역할마다 `plan`을 따로 돌려 Warm-up→롤아웃을 독립 진행하고 `plan::merge`로 status를 합친다(최악 단계 대표, `readyReplicas`는 역할 최소값). 라우터 리소스는 `DynamicObject` SSA로 적용한다. 카탈로그 항목에는 `pool_endpoint`(기본 `http://<cr>-gateway-istio.<ns>.svc.cluster.local:80`, `router.endpointUrl`로 재정의)가 들어가 게이트웨이가 풀을 논리 엔드포인트로 쓴다.
- 이미지 태그·EPP 플래그·플러그인 구성은 Rebellions `coding-assistant-stack` 기준 설계에서 가져온 **가정**이며 실제 클러스터에서 검증되지 않았다.

## 자동 배치 (M7)

`spec.placement.mode: auto`일 때만 동작한다(생략·`manual`은 기존 경로 그대로, 골든 불변). 입력 예: `deploy/k8s/base/samples/auto/exaone-32b-auto.yaml`.

| 모듈 | 책임 |
|------|------|
| `inventory` | 순수 함수. `ResourceSlice`·`ResourceClaim` + 제품 사양표 → 노드 × 제품 → 카드(`sid`) → 장치. 메모리는 슬라이스 `capacity`가 우선, 없으면 사양표. `sid`가 없는 카드당 4칩 제품은 "카드 정렬 불가"로 제외하고 경고(카드당 1칩 제품은 장치 하나가 카드 하나). 사양표에 없는 제품은 제외·경고. 할당된 장치는 claim 라벨 `nopsy.ai/placement-instance=<ns>.<cr>`로 소유자를 알고 라벨이 없으면 `external:<ns>/<claim>`. 사양표 덮어쓰기: ConfigMap `nopsy-placement-specs`의 `products.yaml`(파싱 실패·중복 제품명 등은 거절하고 내장값 유지) |
| `planner` | 순수 함수. 그룹 크기 `{1,2,4,8,16,32}` 중 ① 제품 규칙(`allowCardSplit: false`면 카드당 장치 수 이상, 카드 안은 약수·카드 밖은 배수), ② dtype 지원, ③ 메모리 `가중치 + KV ≤ 장치 메모리 × 그룹 × 0.9`, ④ 재고(카드 안 그룹은 best-fit — 이미 쓰는 카드부터, 카드 밖 그룹은 같은 노드의 완전히 빈 카드만)를 통과한 후보를 순위화한다. `throughput`: 카드 경계 → replica 많은 순 → 작은 그룹, `latency`: 카드 경계 → 큰 그룹 → replica. 탈락 사유(`Rejection`)는 모두 보존한다. `min_fit_group`은 재고와 무관한 최소 적합 크기(재배치 목표 산정) |
| `placement` | 순수 함수. `decide`: 지문(`spec_key`)이 같으면 선택 유지, Warm-up 실패 시 그 크기를 `failedSizes`에 넣고 다음 후보(최대 `MAX_ATTEMPTS`=3), 성공 시 측정값을 `attempts`에 한 번 기록. `effective_spec`(그룹 크기·replicas·CR13 `vllm` tensor 덮어쓰기, 해시·렌더 기준), `validate_auto`, `pin_hash`(claim 템플릿 이름 접미), `accept_move`(재배치 요청 검증·채택) |
| `render::render_with` | `Placed{choice, moving}`을 받아 claim(`sid in [...]` CEL, 카드 안 그룹이면 `matchAttribute sid`, 인스턴스 라벨), Pod `nodeAffinity`(`kubernetes.io/hostname`), Warm-up 측정 스크립트(`task: chat`일 때만)를 추가한다. 이동 중이면 `maxSurge 1`(`maxUnavailable`은 replica ≥ 2일 때 1, 아니면 0), 평시는 기존 `0/1`. 핀만 바뀌면 해시가 같아 Warm-up Job 이름이 같다 |
| `verify` | 순수 함수. `verify_allocation`(실제 claim 장치의 노드·카드·개수·카드 분할 vs 계획), `parse_vllm_metrics`(KV 사용률·선점·실행/대기·TTFT/ITL 히스토그램 p95, 신·구 지표 이름 모두), `build_report`(`Pass`/`Warn`/`Unknown`: KV ≥ 90%, 선점, SLO 초과, Warm-up 대비 ITL 2배 이상) |
| `defrag` | 순수 함수. `plan_moves`: 대기 모델이 필요한 빈 카드 수가 부족한 노드에서, 이동 가능한 `auto` 인스턴스(카드 내 그룹·이동 중 아님·소유 불명 장치 없음)가 쓰는 카드를 비워 다른 카드(일부 쓰는 카드 우선)로 옮기는 최소 이동. 안전장치: 스위치(`enabled`), `max_moves`, 인스턴스당 1회, 겹치는 이동은 `min_available`(replica−1 ≥ 값) 유지, 목적지 여유 필요, 이득 없으면 계획 없음. `fragmentation`: 빈 장치·갇힌 장치·빈 카드 |
| `metrics` | `nopsy_placement_*` 게이지(`group_size`·`replicas`·`spans_cards`·`moving`·`failed_group_sizes`·`kv_cache_usage_percent`·`ttft_p95_ms`·`itl_p95_ms`·`preemptions`·`verdict`·`allocation_mismatch`·`defrag_moves_planned`·`free_devices`·`stranded_devices`·`whole_free_cards`). `main run`이 `NOPSY_OPERATOR_METRICS_ADDR`(기본 `0.0.0.0:9090`)에서 `/metrics`를 노출 |
| `auto` | 위 순수 모듈을 엮는 I/O 경로(`controller::reconcile_once`가 `auto`면 위임) |

- 조정 흐름(`auto`): 검증 → 재고 읽기(DRA가 없으면 404 = 빈 재고) → `decide` → 재배치 어노테이션 → 선택으로 렌더·관측 → 현재 선택의 Warm-up 실패면 `decide`로 다음 후보를 고르고 다시 렌더(한 조정 안에서 최대 `MAX_ATTEMPTS`회) → 적용·`status` → 할당 검증·성적표 → 지표. 후보가 없으면 `Pending`(재고 변화를 30s 간격으로 재확인하고 `defrag` 계획), 시도 소진이면 `Degraded`(기존 Deployment 유지).
- 재배치: `moving`은 새 템플릿 기준 전 replica가 Ready가 될 때까지 유지한다(Deployment `observedGeneration`이 최신이 아니면 Ready 0으로 본다). 이동이 끝나고 Ready가 된 뒤에만 쓰지 않는 claim 템플릿·이전 해시 Warm-up Job을 지운다. 어노테이션 값이 이미 적용된 리비전이면 무시한다.
- 조각모음은 같은 네임스페이스의 `auto` 모델만 대상으로 하며, 계획은 항상 지표(`defrag_moves_planned`)로 보고하되 어노테이션 쓰기는 ConfigMap `nopsy-placement-specs`의 `defrag.yaml`(`enabled`·`maxMoves`·`minAvailable`)이 있으면 그 값을 우선하고, 없으면 환경변수 `NOPSY_DEFRAG=on`(`NOPSY_DEFRAG_MAX_MOVES` 기본 1, `NOPSY_DEFRAG_MIN_AVAILABLE` 기본 1)을 따른다.
- Warm-up 측정: `task: chat`이면 Warm-up 스크립트가 `/v1/models` 성공 후 `/v1/completions` 2회(1토큰·65토큰)로 TTFT와 ITL(= (T65−T1)/64)을 재서 `/dev/termination-log`에 `ttft_ms=… itl_ms=…`로 쓴다(측정 실패는 Warm-up 실패가 아니다). operator는 Job Pod 종료 메시지를 읽는다. 이미지에 `curl`·`awk`가 필요하다.

## 가정·한계

- Warm-up `Job`은 서빙과 같은 이미지·인자로 서버를 띄워 `/v1/models`가 응답하면(= 컴파일·warm-up 완료) 서버를 종료하고 성공 종료한다. 서빙 Deployment는 startup/readiness `/v1/models`(startup 10s×720=2시간, `progressDeadlineSeconds` 7200), liveness `/health`.
- `audio_transcription`은 `vllm-rbln[audio]` 이미지를 요구하지만 operator는 이미지 내용을 검사하지 않는다(샘플은 `audio` 태그 이미지를 사용).
- `rds` 티어의 `/dev/rblnfs*`는 RCNS가 Pod에 제공한다고 가정하고 `initContainer`는 존재만 확인한다.

- 자동 배치는 `disaggregation`과 함께 쓸 수 없고(검증이 거절), CR13 `vllm`의 `pipeline/data` 병렬화는 플래너가 정하지 않는다(`tensor = 그룹 크기`만).
- 평시 롤아웃은 `maxSurge 0`이므로 spec 변경 Warm-up 중에도 기존 Pod가 카드를 쥔다(재계획 때 자기 장치는 빈 것으로 본다). 새 카드로의 무중단 이동은 재배치 경로(`maxSurge 1`)만 보장한다.
- `status.placement.report`는 phase가 `Ready`이고 이동 중이 아닐 때만 갱신하며 operator → Pod 접근은 API 서버 `pods/proxy`를 쓴다(vLLM 포트는 Pod 템플릿의 첫 컨테이너 포트).

## Commands

```bash
cargo test -p nopsy-operator                      # 검증 테이블·렌더러 골든·CRD 일치·조정 루프(가짜 API 서버)·컴파일 캐시 RWX 마운트 (외부 의존 없음)
UPDATE_GOLDEN=1 cargo test -p nopsy-operator --test render golden   # 골든 갱신 후 git diff 검토
UPDATE_CRD=1 cargo test -p nopsy-operator --test crd                # CRD 매니페스트 갱신
cargo run -p nopsy-operator -- crdgen             # CRD YAML 출력
cargo run -p nopsy-operator -- run                # 컨트롤러 실행(현재 kubeconfig/in-cluster)
# 자동 배치 환경변수: NOPSY_OPERATOR_METRICS_ADDR(기본 0.0.0.0:9090), NOPSY_DEFRAG=on|off(기본 off),
#   NOPSY_DEFRAG_MAX_MOVES(기본 1), NOPSY_DEFRAG_MIN_AVAILABLE(기본 1)
# 실제 API 서버 통합 테스트(kind, DRA·NPU 없음 → Warm-up Pod는 Pending; ResourceSlice는 테스트가 직접 만든다):
kind create cluster --name nopsy-test --image kindest/node:v1.34.0
NOPSY_TEST_KUBE_CONTEXT=kind-nopsy-test cargo test -p nopsy-operator --test kind -- --include-ignored
# kind에는 RWX StorageClass가 없어 compile-cache PVC는 Pending이 정상이다.
```

골든 입력은 `deploy/k8s/base/samples/*.yaml`(태스크·제품별 샘플)과 `tests/fixtures/*.yaml`(RDS 등 테스트 전용)이다.

# Nopsy 배포 런북

Kubernetes(NPU 노드 포함)에 Nopsy 스택(operator·gateway·telemetry·admin·Valkey)과 `NopsyModel` 서빙을 올리는 절차. 설계·계약은 [ARCHITECTURE.md](../ARCHITECTURE.md), 컴포넌트 내부는 `crates/*/DESIGN.md`·`frontend/DESIGN.md`.

> 실제 NPU 노드 배포·스모크(Rebel100 RoCE 포함)는 아직 수행하지 않았다. 아래 §8에 미검증 항목을 정리했다.

## 1. 사전 요건

| 항목 | 요건 |
|------|------|
| Kubernetes | **v1.34+** (DRA `resource.k8s.io/v1` GA) |
| NPU 드라이버 | RCNS **NPU Operator를 DRA 모드**로 설치 — `DeviceClass npu.rebellions.ai`, 장치 속성 `productName`·`resource.kubernetes.io/pcieRoot` 노출, 호스트 RSMD(`:50051`) 실행 |
| 스토리지 | **RWX** StorageClass(컴파일 캐시 PVC 공유). `NopsyModel.spec.compileCache.storageClassName`에 지정. K3s는 §1.1 |
| 이미지 | `nopsy-gateway`·`nopsy-telemetry`·`nopsy-operator`·`nopsy-admin`(§2), 서빙 이미지(`repo.rebellions.ai/rebellions/rbln-serve:<tag>`; 오디오는 `vllm-rbln[audio]` 태그) |
| (RDS 오프로딩) | CR13 + `lmcache-rbln` RDS: 노드 라벨 `rebellions.ai/rds.present=true`, `/dev/rblnfs*` 노출 |

### 1.1 K3s RWX StorageClass

Nopsy는 컴파일 캐시 PVC를 항상 `ReadWriteMany`로 만들고 Warm-up·서빙 Pod가 같은 PVC를 읽기·쓰기로 마운트한다. K3s 기본 StorageClass `local-path`는 `ReadWriteOnce`만 지원하므로, `compileCache.storageClassName: rwx`인 PVC는 RWX 클래스가 없으면 `Pending`에 남는다. `rwx`를 클러스터 기본 StorageClass로 바꾸지 않는다.

공통: 모든 K3s 노드에 NFS 클라이언트(`nfs-common` 또는 `nfs-utils`)를 설치한 뒤 CSI를 올린다. 1노드는 `controller.replicas=1`을 유지한다.

```bash
helm repo add csi-driver-nfs https://kubernetes-csi.github.io/csi-driver-nfs
helm repo update csi-driver-nfs
helm install csi-driver-nfs csi-driver-nfs/csi-driver-nfs \
  --namespace kube-system --version 4.13.6 \
  --set controller.replicas=1
```

**1노드(NAS 없음)**: 그 장비에 NFS 서버(`nfs-kernel-server` 또는 `nfs-utils`)를 설치하고 디스크를 내보낸다.

```bash
sudo mkdir -p /var/lib/nopsy/nfs
echo '/var/lib/nopsy/nfs *(rw,sync,no_subtree_check,no_root_squash)' | sudo tee /etc/exports.d/nopsy.exports
sudo exportfs -ra
NODE_IP=$(kubectl get node -o jsonpath='{.items[0].status.addresses[?(@.type=="InternalIP")].address}')
```

**2노드 이상(또는 1노드에 NAS가 있을 때)**: NAS export를 원본으로 쓴다. `NODE_IP` 대신 NAS 주소, `/var/lib/nopsy/nfs` 대신 NAS export 경로를 넣는다. 모든 노드가 그 주소로 NFS를 마운트할 수 있어야 한다.

```bash
kubectl apply -f - <<EOF
apiVersion: storage.k8s.io/v1
kind: StorageClass
metadata:
  name: rwx
provisioner: nfs.csi.k8s.io
parameters:
  server: ${NODE_IP}
  share: /var/lib/nopsy/nfs
reclaimPolicy: Retain
volumeBindingMode: Immediate
allowVolumeExpansion: true
mountOptions:
  - nfsvers=4.1
  - hard
EOF
```

확인: 샘플 CR을 적용하기 전에 시험 PVC가 Bound 되는지 본다.

```bash
kubectl apply -f - <<'EOF'
apiVersion: v1
kind: PersistentVolumeClaim
metadata:
  name: nopsy-rwx-probe
spec:
  accessModes: [ReadWriteMany]
  storageClassName: rwx
  resources:
    requests:
      storage: 1Gi
EOF
kubectl wait --for=jsonpath='{.status.phase}'=Bound pvc/nopsy-rwx-probe --timeout=60s
kubectl delete pvc nopsy-rwx-probe
```

모델 배포 후 `<cr>-compile-cache`도 `RWX`·`Bound`여야 한다(`kubectl -n nopsy-serving get pvc`). Bound 되지 않으면 `kubectl describe pvc`의 `ProvisioningFailed`를 본다.

## 2. 이미지 빌드

**CI(권장)**: `main`에 푸시(머지)하거나 버전 태그를 푸시하면 `.github/workflows/image.yml`이 4개 이미지를 빌드해 GHCR(`ghcr.io/<owner>/nopsy-{gateway,telemetry,operator,admin}`)에 `:sha-<커밋>`(main) 또는 `:<태그>`(v 태그)와 `:latest`로 올린다. `nopsy-admin` 이미지는 멀티스테이지 빌드로 `frontend/` 정적 번들을 `/usr/share/nopsy/console`에 내장한다. 이미지는 `linux/amd64`·`linux/arm64` 멀티 아키텍처 매니페스트이며, 이미지별로 태그된 최근 3개 버전만 남기고 지운다.

```bash
git tag v0.1.0 && git push origin v0.1.0
```

**수동**:

```bash
docker build --target gateway   -t <registry>/nopsy-gateway:<tag>   .
docker build --target telemetry -t <registry>/nopsy-telemetry:<tag> .
docker build --target operator  -t <registry>/nopsy-operator:<tag>  .
docker build --target admin     -t <registry>/nopsy-admin:<tag>     .
docker push ...   # 4개 모두
```

ONNX 가드레일·L3 시맨틱 캐시(`ml-onnx`)는 기본 이미지에 포함하지 않는다(모델·`libonnxruntime` 확정 후 별도 빌드).

## 3. 스택 설치

```bash
kubectl label node <npu-node> nopsy.ai/npu-node=true       # telemetry DaemonSet 대상
```

레지스트리·태그는 `overlays/prod`에서 치환한다. 현재 핀은 GHCR `ghcr.io/didim-app-team/nopsy-*:sha-f969ec5`다.

```yaml
# overlays/prod/kustomization.yaml
resources: [../../deploy/k8s/base]
images:
  - {name: nopsy-gateway,   newName: ghcr.io/didim-app-team/nopsy-gateway,   newTag: sha-f969ec5}
  - {name: nopsy-telemetry, newName: ghcr.io/didim-app-team/nopsy-telemetry, newTag: sha-f969ec5}
  - {name: nopsy-operator,  newName: ghcr.io/didim-app-team/nopsy-operator,  newTag: sha-f969ec5}
  - {name: nopsy-admin,     newName: ghcr.io/didim-app-team/nopsy-admin,     newTag: sha-f969ec5}
```

`nopsy-admin`은 기본 토큰 플레이스홀더 상태에서는 기동을 거부한다(fail-closed). 적용 직후(또는 오버레이 `secretGenerator`로) 관리자 Bearer 토큰의 SHA-256 해시를 주입한다.

```bash
kubectl apply -k overlays/prod

ADMIN_TOKEN=$(openssl rand -hex 24)
ADMIN_HASH=$(printf %s "$ADMIN_TOKEN" | shasum -a 256 | cut -d' ' -f1)
kubectl -n nopsy-serving create secret generic nopsy-admin-token \
  --from-literal=token_sha256="$ADMIN_HASH" --dry-run=client -o yaml | kubectl apply -f -

kubectl -n nopsy-serving get pods
```

네임스페이스는 `nopsy-serving` 하나다. 모델 카탈로그 `ConfigMap`은 `NopsyModel`과 같은 네임스페이스에 있어야 하므로 gateway·admin을 같은 곳에 둔다. gateway Pod는 operator가 첫 카탈로그를 쓸 때까지 `wait-catalog` init 컨테이너에서 대기한다(= 첫 `NopsyModel` 적용 전에는 `Init` 상태가 정상). `nopsy-admin`은 인메모리 30분 시계열·서킷 이벤트 링 버퍼 일관성을 위해 `replicas: 1`로 실행된다.

## 4. 모델 배포

`deploy/k8s/base/samples/`에 태스크별 예시가 있다(ATOM `transformers` LLM·VLM, CR13 `vllm` LLM, 임베딩, 리랭커, Whisper). 환경에 맞게 `image`·`compileCache.storageClassName`·`source.hfId/revision`을 고친 뒤 적용한다.

```bash
kubectl apply -f deploy/k8s/base/samples/exaone-3-5-32b.yaml
kubectl -n nopsy-serving get nopsymodels          # PHASE: WarmingUp → Ready
```

`phase` 의미: `Invalid`(스펙 검증 실패, `status.message`에 모든 위반 사유) · `WarmingUp`(PVC 확보·Warm-up Job·롤아웃 진행) · `Ready` · `Degraded`(Warm-up 실패 — **기존 Deployment와 카탈로그는 유지**, `message`에 사유).

### RBLN Profiler 진단 세션

모델이 `Ready`가 된 뒤 관리 콘솔 **Profile** 탭에서 세션을 연다. replica가 1개면 모델 CR 이름을 입력해야 시작할 수 있다. 세션이 `Ready`가 되면 워밍업 → 측정 요청 수정 → 녹화 → `.pb` 다운로드 → 세션 종료 순서로 진행한다. 받은 파일은 관리자 PC에서 `https://ui.perfetto.dev`로 연다. 세션은 기본 30분 뒤 자동으로 정리된다. 실제 NPU에서 `.pb`가 생성되는지는 아직 실장비로 확인하지 않았다.

- 최초 배포·스펙(이미지·모델·NPU·엔진·태스크) 변경 시 operator가 동일 이미지·인자로 Warm-up Job을 먼저 실행해 컴파일 캐시(RWX PVC)를 채운 뒤에만 Deployment를 롤아웃한다. `replicas` 변경은 Warm-up 없이 즉시 반영된다.
- Cold Compile은 모델에 따라 수십 분~2시간이 걸린다(`startupProbe` `/v1/models`, 최대 2시간, `progressDeadlineSeconds` 7200).
- 게이트드 모델 등 Hugging Face 인증이 필요한 가중치는 현재 CR로 토큰을 주입할 수 없다: 캐시 PVC의 `/cache/hf`에 미리 받아 두거나 접근 가능한 미러를 쓴다.
- CR을 지워도 컴파일 캐시 PVC(`<cr>-compile-cache`)는 남는다. 재배포 시 재사용되며, 불필요하면 `kubectl delete pvc`로 직접 지운다.

### P/D 분리 서빙(Rebel100, `samples/minimax-m2-7-pd.yaml`)

`spec.disaggregation`을 쓰는 CR은 prefill·decode 두 Deployment와 llm-d EPP·`InferencePool`·Gateway를 만든다. 추가 요건: Gateway API + Inference Extension CRD(`InferencePool` `inference.networking.k8s.io/v1`), Gateway 구현체(기본 `istio`; 다른 구현체는 `router.gatewayClassName`·`router.endpointUrl` 지정), dranet(RoCE NIC DRA 드라이버), `router.eppImage`·`routingSidecarImage`를 실제 이미지로 교체. 게이트웨이는 카탈로그의 `pool_endpoint`(기본 `http://<cr>-gateway-istio.nopsy-serving.svc.cluster.local:80`)를 단일 엔드포인트로 호출한다.

### 자동 배치(`samples/auto/exaone-32b-auto.yaml`)

`spec.placement.mode: auto`면 operator가 DRA `ResourceSlice`(드라이버 `npu.rebellions.ai`)로 노드·카드 재고를 읽어 그룹 크기·replica·카드를 고른다(`kubectl get nopsymodel <cr> -o jsonpath='{.status.placement}'`로 선택 근거·시도·성적표 확인). 모델 크기는 `placement.profile`로 선언한다. 제품 사양표(카드당 장치 수·장치 메모리·카드 분할 허용)는 내장값이며 ConfigMap `nopsy-placement-specs`(키 `products.yaml`, `devicesPerCard`·`deviceMemoryGib`·`allowCardSplit`·`dtypes` 목록)로 덮어쓴다. 지표는 operator `:9090/metrics`(`nopsy_placement_*`). 조각모음 스위치는 `nopsy-placement-specs`의 `defrag.yaml`(`enabled`·`maxMoves`·`minAvailable`)이 있으면 환경변수 `NOPSY_DEFRAG*`보다 우선 적용된다(관리 콘솔 운영 설정 탭에서도 편집 가능). 수동 이동은 관리 콘솔 모델 탭 또는 대상 CR 어노테이션 `nopsy.ai/placement-move: '{"revision":<현재+1>,"cards":["<sid>",...]}'`.

## 5. 관리 콘솔 접근 및 가상 키 발급

`nopsy-admin` Service는 `ClusterIP` 전용이므로 `kubectl port-forward` 또는 사내 망 전용 내부 Ingress(외부 공개 금지)로 접근한다.

```bash
kubectl -n nopsy-serving port-forward svc/nopsy-admin 8081:80 &
# 브라우저에서 http://localhost:8081 접속 후 §3의 $ADMIN_TOKEN 입력 (sessionStorage에만 저장)
```

콘솔의 **키** 탭(또는 `POST /api/admin/v1/keys`)에서 키를 발급하면 평문 토큰(`nopsy_<key_id>_<secret>`)이 **1회만** 반환되고, `nopsy-gateway-keys` Secret에는 SHA-256 해시만 기록되어 gateway가 파일 변경 워처로 자동 반영한다.

CLI로 직접 Secret을 생성할 수도 있다:

```bash
SECRET=$(openssl rand -hex 24)                 # '_' 가 없는 임의 문자열
HASH=$(printf %s "$SECRET" | shasum -a 256 | cut -d' ' -f1)
cat > keys.yaml <<YAML
- key_id: vk_team_a
  tenant_id: team-a
  secret_sha256: $HASH
  allowed_models: [exaone-3.5-32b]
  rpm_limit: 600
  tpm_limit: 200000
  max_concurrent_streams: 8
YAML
kubectl -n nopsy-serving create secret generic nopsy-gateway-keys --from-file=keys.yaml --dry-run=client -o yaml | kubectl apply -f -
# 클라이언트 토큰: nopsy_vk_team_a_$SECRET   (key_id = "vk_team_a")
```

필드 의미는 ARCHITECTURE.md §3.2. 키 파일은 Git에 커밋하지 않는다.

## 6. 동작 확인

```bash
kubectl -n nopsy-serving port-forward svc/nopsy-gateway 8080:80 &
curl -s localhost:8080/v1/models -H "authorization: Bearer nopsy_vk_team_a_$SECRET"
curl -s localhost:8080/v1/chat/completions -H "authorization: Bearer nopsy_vk_team_a_$SECRET" \
  -H 'content-type: application/json' \
  -d '{"model":"exaone-3.5-32b","temperature":0,"messages":[{"role":"user","content":"안녕"}]}' -i
```

응답 헤더 `x-nopsy-cache-status`(`MISS`/`HIT_L1`/`HIT_L2`/`BYPASS`)·`x-nopsy-backend-pool`·`x-nopsy-resolved-model`로 경로를 확인한다. gateway 메트릭은 Pod의 `:9090/metrics`, telemetry는 `:9400/metrics`, operator는 `:9090/metrics`이며, `nopsy-admin`이 이를 5초 주기로 스크레이프해 콘솔의 최근 30분 시계열 차트로 보여 준다.

엔드포인트는 telemetry가 서빙 Pod(`nopsy.ai/model` 라벨, Ready)별 스냅샷을 Valkey(`nopsy:health:endpoint:*`)에 게시하면 gateway가 발견한다. 스냅샷이 없으면 해당 모델은 라우팅 후보가 없어 실패한다 — `kubectl -n nopsy-serving logs ds/nopsy-telemetry`로 RSMD 연결·PodResources 접근을 확인한다.

## 7. 로컬 검증(NPU 없음)

```bash
cargo test --workspace                                  # 단위·Mock 통합
(cd frontend && npm ci && npm run check:openapi && npm run lint && npm test && npm run test:e2e)

docker compose -f docker-compose.test.yml up -d --wait  # + Valkey 통합
NOPSY_TEST_VALKEY_URL=redis://127.0.0.1:6390 cargo test --workspace -- --ignored

kind create cluster --name nopsy-test --image kindest/node:v1.34.0   # operator·admin ↔ 실제 API 서버
NOPSY_TEST_KUBE_CONTEXT=kind-nopsy-test cargo test -p nopsy-operator --test kind -- --include-ignored
# kind에는 RWX 프로비저너가 없어 `<cr>-compile-cache`는 ReadWriteMany·Pending이 정상이다.
NOPSY_TEST_KUBE_CONTEXT=kind-nopsy-test cargo test -p nopsy-admin --test kind -- --include-ignored

deploy/smoke/smoke.sh                                   # Mock 서빙·K8s → gateway·admin 컨테이너 → 사용량 조회·키 발급·인증
kubectl kustomize deploy/k8s/base | kubeconform -strict -ignore-missing-schemas -summary
```

## 8. 미검증(실장비 필요)

- DRA 모드 NPU Operator 하에서 `ResourceClaimTemplate`(CEL `productName`·`pcieRoot` 제약) 스케줄링, RSMD·Kubelet PodResources(DRA `cdi_devices`) 해석.
- `vllm-rbln` 서빙 인자·`lmcache-rbln` 환경변수(CPU/RDS)의 실제 동작, `--kv-transfer-config` 형식.
- 자동 배치: 실제 `npu.rebellions.ai` 드라이버가 게시하는 `ResourceSlice`(`sid` 유일성·`capacity.memory`)와 CEL `sid in [...]` 할당, vLLM `/metrics` 이름, Warm-up 측정 스크립트(`curl`·`awk` 존재), `RBLN-CR13`·`RBLN-CA22` 실제 장치 메모리.
- P/D 분리: EPP·routing sidecar 플래그·이미지, NIXL RoCE KV 전송, `InferencePool` 라우팅(1P1D 수동 스모크).
- Rebel100(CR13) RoCE/RDS 경로, 실제 Cold Compile 시간과 PVC 용량 산정.
- K3s 1노드 로컬 NFS·2노드 이상 NAS에서 StorageClass `rwx`로 `<cr>-compile-cache` Bound와 Warm-up 기록.
- `ml-onnx` 가드레일·L3 시맨틱 캐시의 실모델 벤치마크.

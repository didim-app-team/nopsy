import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { adminApi, type Schemas } from "../api/client";
import { ErrorBanner } from "../components/ErrorBanner";
import { PageHeader } from "../components/PageHeader";

type Spec = Schemas["NopsyModelSpecSchema"];
type Modality = Schemas["ModalitySchema"];
type Task = Schemas["TaskSchema"];

const ALL_MODALITIES: Modality[] = ["text", "image", "audio"];

const MANAGED_ENGINE_FLAGS = new Set([
  "--model",
  "--served-model-name",
  "--revision",
  "--model-impl",
  "--host",
  "--port",
  "--max-model-len",
  "--block-size",
  "--max-num-batched-tokens",
  "--max-num-seqs",
  "--rbln-num-devices-per-local-rank",
  "--tensor-parallel-size",
  "-tp",
  "--pipeline-parallel-size",
  "-pp",
  "--data-parallel-size",
  "-dp",
  "--runner",
  "--enable-prefix-caching",
  "--no-enable-prefix-caching",
  "--rbln-sub-block-size",
  "--prefix-match-unit",
  "--kv-cache-dtype",
  "--gpu-memory-utilization",
  "--kv-transfer-config",
  "--kv-events-config",
]);

const DEFAULT_SPEC: Spec = {
  servedModelName: "qwen2.5-7b",
  source: { hfId: "Qwen/Qwen2.5-7B-Instruct", revision: null },
  task: "chat",
  modalities: ["text"],
  image: "rebellions/vllm-rbln:0.12.0",
  npu: { product: "RBLN-CA25", devicesPerReplica: 4, samePcieRoot: false },
  replicas: 1,
  engine: {
    modelImpl: "transformers",
    maxModelLen: 8192,
    blockSize: 4096,
    maxNumBatchedTokens: 512,
    maxNumSeqs: 4,
    parallelism: null,
    kvCache: {
      dtype: "auto",
      prefixCaching: true,
      subBlockSize: 512,
      prefixMatchUnit: null,
      gpuMemoryUtilization: null,
      offload: null,
    },
    mmLimits: null,
    extraArgs: [],
  },
  compileCache: { storageClassName: null, size: "50Gi" },
  resources: null,
  disaggregation: null,
  placement: null,
};

function cloneSpec(s: Spec): Spec {
  return JSON.parse(JSON.stringify(s)) as Spec;
}

function isPowerOfTwo(n: number): boolean {
  return Number.isInteger(n) && n >= 1 && (n & (n - 1)) === 0;
}

function parseExtraArgs(raw: string): string[] {
  const trimmed = raw.trim();
  return trimmed ? trimmed.split(/\s+/).filter(Boolean) : [];
}

function validateFormSpec(spec: Spec, disaggError: string | null, gpuUtilError: string | null): string | null {
  if (disaggError) return disaggError;
  if (gpuUtilError) return gpuUtilError;

  const isAtom = spec.npu.product === "RBLN-CA22" || spec.npu.product === "RBLN-CA25";
  const isPooling = spec.task === "embedding" || spec.task === "rerank";
  const impl = isPooling ? "transformers" : (spec.engine.modelImpl ?? "transformers");
  const isAuto = spec.placement?.mode === "auto";
  const hasDisagg = spec.disaggregation != null;

  if (!spec.servedModelName.trim()) return "서빙 모델명(servedModelName)을 입력하세요";
  if (!spec.source.hfId.trim()) return "HuggingFace ID(source.hfId)를 입력하세요";
  if (!spec.image.trim()) return "컨테이너 이미지(image)를 입력하세요";
  if (!spec.compileCache.size.trim()) return "컴파일 캐시 크기(compileCache.size)를 입력하세요";
  if (!Number.isInteger(spec.replicas) || spec.replicas < 0) return "레플리카 수는 0 이상의 정수여야 합니다";
  if (!Number.isInteger(spec.npu.devicesPerReplica) || spec.npu.devicesPerReplica < 1) {
    return "레플리카당 장치 수는 1 이상이어야 합니다";
  }
  if (!Number.isInteger(spec.engine.maxModelLen) || spec.engine.maxModelLen < 1) {
    return "최대 컨텍스트 길이(maxModelLen)는 1 이상이어야 합니다";
  }

  if (isAtom && spec.engine.modelImpl === "vllm") {
    return `${spec.npu.product}는 modelImpl transformers만 지원합니다`;
  }
  if (!isAtom && !isPooling && !spec.engine.modelImpl) {
    return `${spec.npu.product}는 실행 백엔드(modelImpl) 지정이 필수입니다`;
  }
  if (isPooling && spec.engine.modelImpl === "vllm") {
    return "embedding/rerank 태스크는 modelImpl transformers만 지원합니다";
  }

  if (isAtom && spec.engine.parallelism != null) {
    return "ATOM 제품에서는 병렬화(parallelism)를 지정할 수 없습니다";
  }
  if (!isAtom && impl === "transformers") {
    if (spec.npu.devicesPerReplica !== 1) {
      return "RBLN-CR13 + transformers는 레플리카당 장치 수 1만 허용합니다";
    }
    if (spec.engine.parallelism != null) {
      return "병렬화(parallelism)는 RBLN-CR13 + vllm에서만 사용할 수 있습니다";
    }
  }
  if (!isAtom && impl === "vllm" && !hasDisagg && !isAuto) {
    const p = spec.engine.parallelism ?? { tensor: 1, pipeline: 1, data: 1 };
    if (p.tensor < 1 || p.pipeline < 1 || p.data < 1) {
      return "병렬화(tensor·pipeline·data) 값은 모두 1 이상이어야 합니다";
    }
    const product = p.tensor * p.pipeline * p.data;
    if (product !== spec.npu.devicesPerReplica) {
      return `병렬화 곱(${product})이 레플리카당 장치 수(${spec.npu.devicesPerReplica})와 일치해야 합니다`;
    }
    if (p.pipeline > 1 && p.data > 1) {
      return "병렬화 pipeline > 1과 data > 1은 동시에 사용할 수 없습니다";
    }
    if (p.pipeline > 1 && (spec.engine.maxNumSeqs ?? 0) < p.pipeline) {
      return `maxNumSeqs는 pipeline(${p.pipeline}) 이상이어야 합니다`;
    }
  }

  const naiveDefault = isPooling || spec.task === "audio_transcription";
  const blockSize = spec.engine.blockSize;
  const effectiveBlock = blockSize ?? (naiveDefault ? spec.engine.maxModelLen : null);
  if (blockSize == null) {
    if (!naiveDefault) return "이 태스크에는 KV 블록 크기(blockSize)가 필수입니다";
  } else {
    if (!isPowerOfTwo(blockSize)) return `blockSize(${blockSize})는 2의 거듭제곱이어야 합니다`;
    const minBlock = !isAtom && impl === "vllm" ? 512 : 1024;
    const maxBlock = isAtom ? 32768 : 16384;
    if (blockSize < minBlock || blockSize > maxBlock) {
      return `blockSize(${blockSize})는 ${minBlock}..=${maxBlock} 범위여야 합니다`;
    }
    if (blockSize > spec.engine.maxModelLen) return "blockSize는 maxModelLen을 초과할 수 없습니다";
    if (impl === "transformers" && blockSize < spec.engine.maxModelLen && spec.engine.maxModelLen % blockSize !== 0) {
      return `Flash Attention 사용 시 maxModelLen은 blockSize(${blockSize})의 배수여야 합니다`;
    }
  }

  const kv = spec.engine.kvCache;
  if (kv) {
    if (kv.gpuMemoryUtilization != null && !(kv.gpuMemoryUtilization > 0 && kv.gpuMemoryUtilization <= 1)) {
      return "NPU 메모리 이용률은 (0, 1] 범위여야 합니다";
    }
    if (kv.subBlockSize != null && kv.prefixMatchUnit != null) {
      return "subBlockSize와 prefixMatchUnit은 동시에 지정할 수 없습니다";
    }
    if (kv.prefixCaching && kv.subBlockSize != null) {
      const sub = kv.subBlockSize;
      if (effectiveBlock != null && (sub <= 0 || sub >= effectiveBlock || effectiveBlock % sub !== 0)) {
        return `subBlockSize(${sub})는 blockSize(${effectiveBlock})보다 작은 약수여야 합니다`;
      }
      const mnbt = spec.engine.maxNumBatchedTokens;
      if (impl === "vllm" && mnbt != null && sub > mnbt) {
        return `vllm에서 subBlockSize(${sub})는 maxNumBatchedTokens(${mnbt}) 이하여야 합니다`;
      }
      if (impl === "transformers") {
        if (mnbt == null) return "transformers에서 subBlockSize 사용 시 maxNumBatchedTokens가 필수입니다";
        if (sub < mnbt || mnbt <= 0 || sub % mnbt !== 0) {
          return `transformers에서 subBlockSize(${sub})는 maxNumBatchedTokens(${mnbt}) 이상의 배수여야 합니다`;
        }
      }
    }
    const cr13Vllm = spec.npu.product === "RBLN-CR13" && impl === "vllm";
    if (kv.dtype === "fp8" && !(cr13Vllm && effectiveBlock != null && effectiveBlock < spec.engine.maxModelLen)) {
      return "KV 캐시 fp8은 RBLN-CR13 + vllm + blockSize < maxModelLen 조건에서만 지원됩니다";
    }
    const tier = kv.offload?.tier ?? "none";
    if (tier !== "none") {
      if (!cr13Vllm) return "KV 오프로딩은 RBLN-CR13 + vllm에서만 지원됩니다";
      if (tier === "cpu") {
        const cpuMax = kv.offload?.cpuMaxGb ?? 0;
        const memGb = spec.resources?.memoryGb ?? 0;
        if (cpuMax < 1 || memGb <= cpuMax) {
          return "CPU 오프로딩 시 Pod 메모리(GiB)가 CPU 캐시 상한(cpuMaxGb > 0)보다 커야 합니다";
        }
      }
      if (tier === "rds" && kv.gpuMemoryUtilization != null && kv.gpuMemoryUtilization > 0.85) {
        return "RDS 오프로딩 티어에서 NPU 메모리 이용률은 0.85 이하여야 합니다";
      }
    }
  }

  for (const arg of spec.engine.extraArgs ?? []) {
    const flag = arg.split("=")[0];
    if (
      MANAGED_ENGINE_FLAGS.has(flag) ||
      (hasDisagg && (flag === "--speculative-config" || flag === "--enable-expert-parallel"))
    ) {
      return `extraArgs에 전용 필드 플래그(${flag})를 중복 지정할 수 없습니다`;
    }
  }

  if (isAuto && !spec.placement?.profile) {
    return "자동 배치(auto) 모드에는 모델 프로파일 입력이 필수입니다";
  }

  return null;
}

export function ModelsView() {
  const [models, setModels] = useState<Schemas["NopsyModelItem"][]>([]);
  const [catalog, setCatalog] = useState<Schemas["CatalogModelSchema"][]>([]);
  const [error, setError] = useState<unknown>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Per-model delete confirmation & manual move input
  const [confirmInputs, setConfirmInputs] = useState<Record<string, string>>({});
  const [moveInputs, setMoveInputs] = useState<Record<string, string>>({});

  // Create/Edit state (Form + JSON dual mode)
  const [editorMode, setEditorMode] = useState<"form" | "json">("form");
  const [newName, setNewName] = useState("");
  const [formSpec, setFormSpec] = useState<Spec>(() => cloneSpec(DEFAULT_SPEC));
  const [gpuUtilText, setGpuUtilText] = useState("");
  const [extraArgsText, setExtraArgsText] = useState("");
  const [disaggJson, setDisaggJson] = useState("");
  const [specJson, setSpecJson] = useState(() => JSON.stringify(DEFAULT_SPEC, null, 2));
  const [editingModel, setEditingModel] = useState<Schemas["NopsyModelItem"] | null>(null);
  const [scaleZeroConfirm, setScaleZeroConfirm] = useState("");
  const editorRef = useRef<HTMLElement>(null);

  const applySpecToForm = (s: Spec) => {
    const cloned = cloneSpec(s);
    setFormSpec(cloned);
    setGpuUtilText(
      cloned.engine.kvCache?.gpuMemoryUtilization != null
        ? String(cloned.engine.kvCache.gpuMemoryUtilization)
        : "",
    );
    setExtraArgsText((cloned.engine.extraArgs ?? []).join(" "));
    setDisaggJson(cloned.disaggregation != null ? JSON.stringify(cloned.disaggregation, null, 2) : "");
  };

  const builtFormResult = useMemo(() => {
    let disaggVal: unknown = null;
    let disaggErr: string | null = null;
    if (disaggJson.trim() !== "") {
      try {
        const parsed: unknown = JSON.parse(disaggJson);
        if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
          disaggErr = "P/D 분리 설정은 JSON 객체여야 합니다";
        } else {
          disaggVal = parsed;
        }
      } catch (err) {
        disaggErr = `P/D JSON 오류: ${String(err)}`;
      }
    }

    let gpuUtilVal: number | null = null;
    let gpuUtilErr: string | null = null;
    if (gpuUtilText.trim() !== "") {
      const n = Number(gpuUtilText);
      if (!Number.isFinite(n)) {
        gpuUtilErr = "NPU 메모리 이용률은 숫자여야 합니다";
      } else {
        gpuUtilVal = n;
      }
    }

    const baseKv = formSpec.engine.kvCache ?? {
      dtype: "auto",
      prefixCaching: false,
      subBlockSize: null,
      prefixMatchUnit: null,
      gpuMemoryUtilization: null,
      offload: null,
    };

    const spec: Spec = {
      ...formSpec,
      engine: {
        ...formSpec.engine,
        kvCache: {
          ...baseKv,
          gpuMemoryUtilization: gpuUtilVal,
        },
        extraArgs: parseExtraArgs(extraArgsText),
      },
      disaggregation: disaggVal,
    };

    const validationError = validateFormSpec(spec, disaggErr, gpuUtilErr);
    return { spec, error: validationError };
  }, [formSpec, gpuUtilText, extraArgsText, disaggJson]);

  const parsedJson = useMemo(() => {
    try {
      const value: unknown = JSON.parse(specJson);
      if (typeof value !== "object" || value === null || Array.isArray(value)) {
        return { spec: null, error: "최상위는 JSON 객체여야 합니다" };
      }
      return { spec: value as Spec, error: null };
    } catch (err) {
      return { spec: null, error: String(err) };
    }
  }, [specJson]);

  const activeSpec = editorMode === "form" ? builtFormResult.spec : parsedJson.spec;
  const activeError = editorMode === "form" ? builtFormResult.error : parsedJson.error;

  const targetLabel = editingModel ? editingModel.name : newName.trim();
  const needsScaleZeroConfirm = activeSpec?.replicas === 0;
  const canSubmit =
    activeSpec !== null &&
    activeError === null &&
    (editingModel !== null || targetLabel !== "") &&
    (!needsScaleZeroConfirm || (targetLabel !== "" && scaleZeroConfirm.trim() === targetLabel));

  const switchMode = (next: "form" | "json") => {
    if (next === editorMode) return;
    if (next === "json") {
      setSpecJson(JSON.stringify(builtFormResult.spec, null, 2));
      setEditorMode("json");
    } else if (parsedJson.spec) {
      applySpecToForm({
        ...cloneSpec(DEFAULT_SPEC),
        ...parsedJson.spec,
      });
      setEditorMode("form");
    }
  };

  const startEdit = (m: Schemas["NopsyModelItem"]) => {
    setEditingModel(m);
    applySpecToForm(m.spec);
    setSpecJson(JSON.stringify(m.spec, null, 2));
    setScaleZeroConfirm("");
    editorRef.current?.scrollIntoView?.({ behavior: "smooth", block: "start" });
  };

  const resetEditor = () => {
    setEditingModel(null);
    applySpecToForm(DEFAULT_SPEC);
    setSpecJson(JSON.stringify(DEFAULT_SPEC, null, 2));
    setScaleZeroConfirm("");
  };

  const formatSpec = () => {
    if (parsedJson.spec) setSpecJson(JSON.stringify(parsedJson.spec, null, 2));
  };

  const load = async () => {
    try {
      const res = await adminApi.listModels();
      setModels(res.models);
      setCatalog(res.catalog);
    } catch (err) {
      setError(err);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const updateEngine = (patch: Partial<Spec["engine"]>) => {
    setFormSpec((prev) => ({ ...prev, engine: { ...prev.engine, ...patch } }));
  };

  const updateKvCache = (patch: Partial<NonNullable<Spec["engine"]["kvCache"]>>) => {
    setFormSpec((prev) => ({
      ...prev,
      engine: {
        ...prev.engine,
        kvCache: {
          dtype: "auto",
          prefixCaching: false,
          subBlockSize: null,
          prefixMatchUnit: null,
          gpuMemoryUtilization: null,
          offload: null,
          ...(prev.engine.kvCache ?? {}),
          ...patch,
        },
      },
    }));
  };

  const handleProductChange = (product: string) => {
    setFormSpec((prev) => {
      const isAtom = product === "RBLN-CA22" || product === "RBLN-CA25";
      const nextImpl = isAtom ? "transformers" : (prev.engine.modelImpl ?? "transformers");
      const nextParallelism =
        !isAtom && nextImpl === "vllm"
          ? (prev.engine.parallelism ?? { tensor: 1, pipeline: 1, data: 1 })
          : null;
      return {
        ...prev,
        npu: { ...prev.npu, product },
        engine: {
          ...prev.engine,
          modelImpl: nextImpl,
          parallelism: nextParallelism,
        },
      };
    });
  };

  const handleModelImplChange = (modelImpl: string) => {
    setFormSpec((prev) => {
      const isAtom = prev.npu.product === "RBLN-CA22" || prev.npu.product === "RBLN-CA25";
      const nextParallelism =
        !isAtom && modelImpl === "vllm" && prev.placement?.mode !== "auto"
          ? (prev.engine.parallelism ?? { tensor: 1, pipeline: 1, data: 1 })
          : null;
      return {
        ...prev,
        engine: {
          ...prev.engine,
          modelImpl,
          parallelism: nextParallelism,
        },
      };
    });
  };

  const toggleModality = (mod: Modality, checked: boolean) => {
    setFormSpec((prev) => {
      const current = prev.modalities ?? ["text"];
      const next = checked
        ? current.includes(mod)
          ? current
          : [...current, mod]
        : current.filter((x) => x !== mod);
      return {
        ...prev,
        modalities: next,
        engine: {
          ...prev.engine,
          mmLimits: next.includes("image") ? prev.engine.mmLimits : null,
        },
      };
    });
  };

  const handleDelete = async (m: Schemas["NopsyModelItem"]) => {
    setError(null);
    setNotice(null);
    const typed = confirmInputs[m.name] ?? "";
    try {
      await adminApi.deleteModel(m.name, typed, m.resource_version);
      setNotice(`모델 '${m.name}'이 삭제되었습니다.`);
      await load();
    } catch (err) {
      setError(err);
    }
  };

  const handleMove = async (m: Schemas["NopsyModelItem"]) => {
    setError(null);
    setNotice(null);
    const cards = (moveInputs[m.name] ?? "")
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    try {
      const res = await adminApi.moveModel(m.name, cards, m.resource_version);
      setNotice(`수동 재배치 어노테이션 기록 완료 (revision=${res.revision}).`);
      await load();
    } catch (err) {
      setError(err);
    }
  };

  const handleSubmitSpec = async (e: FormEvent) => {
    e.preventDefault();
    setError(null);
    setNotice(null);

    if (!activeSpec || activeError) {
      setError(activeError ?? "스펙을 확인하세요.");
      return;
    }

    const targetName = editingModel ? editingModel.name : newName.trim();
    const confirmVal = activeSpec.replicas === 0 ? scaleZeroConfirm.trim() : null;

    try {
      if (editingModel) {
        await adminApi.updateModel(
          editingModel.name,
          { spec: activeSpec, confirm: confirmVal },
          editingModel.resource_version,
        );
        setNotice(`모델 '${editingModel.name}' 스펙이 갱신되었습니다.`);
        resetEditor();
      } else {
        await adminApi.createModel({ name: targetName, spec: activeSpec, confirm: confirmVal });
        setNotice(`모델 '${targetName}' CR이 생성되었습니다.`);
        setNewName("");
      }
      setScaleZeroConfirm("");
      await load();
    } catch (err) {
      setError(err);
    }
  };

  const isCr13 = formSpec.npu.product === "RBLN-CR13";
  const isVllm = formSpec.engine.modelImpl === "vllm";
  const isAutoPlacement = formSpec.placement?.mode === "auto";
  const showParallelism = (isCr13 && isVllm && !isAutoPlacement) || formSpec.engine.parallelism != null;
  const kv = formSpec.engine.kvCache;
  const offloadTier = kv?.offload?.tier ?? "none";
  const hasImageModality = (formSpec.modalities ?? []).includes("image");

  return (
    <section className="view-section">
      <PageHeader
        title="NopsyModel 선언형 모델 관리"
        description={`활성 카탈로그 등록 모델: ${catalog.map((c) => `${c.name} (${c.task})`).join(", ") || "없음"}`}
        meta={`${models.length}개 모델`}
      />
      <ErrorBanner error={error} onDismiss={() => setError(null)} />
      {notice && <div className="banner banner-ok">{notice}</div>}

      <div className="models-layout">
        <div className="models-list">
          {models.length === 0 && <div className="card muted">등록된 NopsyModel이 없습니다.</div>}
          {models.map((m) => {
            const pl = m.status?.placement;
            const typedConfirm = confirmInputs[m.name] ?? "";
            const canDelete = typedConfirm === m.name;
            const par = m.spec.engine.parallelism;

            return (
              <div
                key={m.name}
                className={`card${editingModel?.name === m.name ? " card-editing" : ""}`}
                data-testid={`model-card-${m.name}`}
              >
                <div className="row-between">
                  <div>
                    <h3>
                      {m.name} <span className="muted">({m.spec.servedModelName})</span>
                    </h3>
                    <p className="muted">
                      제품: {m.spec.npu.product} ({m.spec.npu.devicesPerReplica}칩 × {m.spec.replicas}레플리카) | 태스크:{" "}
                      {m.spec.task} | 카탈로그 등재: {m.in_catalog ? "예" : "아니오"}
                    </p>
                    <p className="muted">
                      백엔드: {m.spec.engine.modelImpl ?? "transformers"} | 컨텍스트: {m.spec.engine.maxModelLen} | 블록:{" "}
                      {m.spec.engine.blockSize ?? "-"} | 동시 시퀀스: {m.spec.engine.maxNumSeqs ?? "-"}
                      {par ? ` | TP ${par.tensor}·PP ${par.pipeline}·DP ${par.data}` : ""}
                    </p>
                  </div>
                  <span
                    className={`badge ${
                      m.status?.phase === "Ready"
                        ? "badge-ok"
                        : m.status?.phase === "Degraded" || m.status?.phase === "Invalid"
                          ? "badge-danger"
                          : "badge-warn"
                    }`}
                  >
                    {m.status?.phase ?? "Pending"} (Ready {m.status?.readyReplicas ?? 0}/{m.spec.replicas})
                  </span>
                </div>

                {pl && (
                  <div className="subcard">
                    <strong>
                      자동 배치 성적표 (revision #{pl.revision}{pl.moving ? ", 이동 중" : ""}):{" "}
                      <span>{pl.report?.verdict ?? "Unknown"}</span>
                    </strong>
                    {pl.selected && (
                      <p className="muted">
                        선택: {pl.selected.groupSize}칩 × {pl.selected.replicas} | 카드:{" "}
                        {pl.selected.cards.join(", ")} | 노드: {pl.selected.nodes.join(", ")} ({pl.selected.rationale})
                      </p>
                    )}
                    {pl.report && (
                      <p className="muted">
                        KV {pl.report.kvUsagePct ?? 0}% | TTFT p95 {pl.report.ttftP95Ms ?? 0}ms | ITL p95{" "}
                        {pl.report.itlP95Ms ?? 0}ms | 선점 {pl.report.preemptions ?? 0}
                      </p>
                    )}
                    {pl.conditions && pl.conditions.length > 0 && (
                      <ul className="muted">
                        {pl.conditions.map((c, idx) => (
                          <li key={idx}>
                            {c.type}={c.status}: {c.reason ?? ""} {c.message ?? ""}
                          </li>
                        ))}
                      </ul>
                    )}
                  </div>
                )}

                <div className="model-actions">
                  <div className="action-group">
                    <span className="action-group-label">스펙</span>
                    <button type="button" className="btn-secondary" onClick={() => startEdit(m)}>
                      스펙 편집
                    </button>
                  </div>

                  <div className="action-group">
                    <span className="action-group-label">수동 재배치</span>
                    <div className="inline-edit">
                      <input
                        aria-label={`${m.name} 재배치 카드`}
                        placeholder="목적지 카드 sid (예: n1-card2)"
                        value={moveInputs[m.name] ?? ""}
                        onChange={(e) =>
                          setMoveInputs((prev) => ({ ...prev, [m.name]: e.target.value }))
                        }
                      />
                      <button
                        type="button"
                        className="btn-secondary"
                        onClick={() => void handleMove(m)}
                      >
                        재배치 요청
                      </button>
                    </div>
                  </div>

                  <div className="action-group action-group-danger">
                    <span className="action-group-label">위험 구역 · 모델명을 입력해야 삭제</span>
                    <div className="inline-edit">
                      <input
                        aria-label={`${m.name} 삭제 확인`}
                        placeholder={m.name}
                        value={typedConfirm}
                        onChange={(e) =>
                          setConfirmInputs((prev) => ({ ...prev, [m.name]: e.target.value }))
                        }
                      />
                      <button
                        type="button"
                        className="btn-danger"
                        disabled={!canDelete}
                        onClick={() => void handleDelete(m)}
                      >
                        모델 삭제
                      </button>
                    </div>
                  </div>
                </div>
              </div>
            );
          })}
        </div>

        <section ref={editorRef} className="card editor-panel" aria-label="모델 스펙 편집기">
          <form onSubmit={handleSubmitSpec}>
            <div className="editor-header">
              <div>
                <span className={`badge ${editingModel ? "badge-warn" : "badge-ok"}`}>
                  {editingModel ? "수정" : "생성"}
                </span>
                <h3>{editingModel ? `모델 수정: ${editingModel.name}` : "새 NopsyModel 생성"}</h3>
                {editingModel && (
                  <p className="muted">resourceVersion: {editingModel.resource_version}</p>
                )}
              </div>
              <div className="segmented" role="group" aria-label="편집 방식">
                <button
                  type="button"
                  className={`segmented-btn${editorMode === "form" ? " segmented-btn-active" : ""}`}
                  disabled={editorMode === "json" && parsedJson.error !== null}
                  onClick={() => switchMode("form")}
                >
                  폼 편집
                </button>
                <button
                  type="button"
                  className={`segmented-btn${editorMode === "json" ? " segmented-btn-active" : ""}`}
                  onClick={() => switchMode("json")}
                >
                  JSON 편집
                </button>
              </div>
            </div>

            {!editingModel && (
              <label>
                CR 이름 (metadata.name)
                <input
                  value={newName}
                  onChange={(e) => setNewName(e.target.value)}
                  placeholder="qwen25-7b"
                  required
                />
              </label>
            )}

            {editorMode === "form" ? (
              <>
                <div className="row-between">
                  <span className="muted">전용 필드 검증 상태</span>
                  <span
                    role="status"
                    className={activeError ? "json-status json-status-error" : "json-status json-status-ok"}
                  >
                    {activeError ?? "유효한 스펙"}
                  </span>
                </div>

                <fieldset className="fieldset">
                  <legend>기본 · 모델 · NPU 배치</legend>
                  <div className="fieldset-grid" style={{ gap: "0.65rem" }}>
                    <label>
                      서빙 모델명
                      <input
                        value={formSpec.servedModelName}
                        onChange={(e) => setFormSpec((p) => ({ ...p, servedModelName: e.target.value }))}
                      />
                    </label>
                    <label>
                      태스크
                      <select
                        value={formSpec.task}
                        onChange={(e) => setFormSpec((p) => ({ ...p, task: e.target.value as Task }))}
                      >
                        <option value="chat">chat</option>
                        <option value="embedding">embedding</option>
                        <option value="rerank">rerank</option>
                        <option value="audio_transcription">audio_transcription</option>
                      </select>
                    </label>
                    <label>
                      HuggingFace ID
                      <input
                        value={formSpec.source.hfId}
                        onChange={(e) =>
                          setFormSpec((p) => ({ ...p, source: { ...p.source, hfId: e.target.value } }))
                        }
                      />
                    </label>
                    <label>
                      리비전 (선택)
                      <input
                        value={formSpec.source.revision ?? ""}
                        placeholder="main 또는 커밋 SHA"
                        onChange={(e) =>
                          setFormSpec((p) => ({
                            ...p,
                            source: { ...p.source, revision: e.target.value.trim() || null },
                          }))
                        }
                      />
                    </label>
                  </div>

                  <label>
                    컨테이너 이미지
                    <input
                      value={formSpec.image}
                      onChange={(e) => setFormSpec((p) => ({ ...p, image: e.target.value }))}
                    />
                  </label>

                  <div className="action-bar">
                    <span className="action-group-label">입력 모달리티:</span>
                    {ALL_MODALITIES.map((mod) => (
                      <label key={mod} className="checkbox-label">
                        <input
                          type="checkbox"
                          checked={(formSpec.modalities ?? ["text"]).includes(mod)}
                          onChange={(e) => toggleModality(mod, e.target.checked)}
                        />
                        {mod}
                      </label>
                    ))}
                  </div>

                  <div className="fieldset-grid" style={{ gap: "0.65rem" }}>
                    <label>
                      NPU 제품
                      <select
                        value={formSpec.npu.product}
                        onChange={(e) => handleProductChange(e.target.value)}
                      >
                        <option value="RBLN-CA22">RBLN-CA22 (ATOM)</option>
                        <option value="RBLN-CA25">RBLN-CA25 (ATOM-Max)</option>
                        <option value="RBLN-CR13">RBLN-CR13 (Rebel100)</option>
                      </select>
                    </label>
                    <label>
                      레플리카당 장치 수
                      <input
                        type="number"
                        min={1}
                        value={formSpec.npu.devicesPerReplica}
                        onChange={(e) =>
                          setFormSpec((p) => ({
                            ...p,
                            npu: {
                              ...p.npu,
                              devicesPerReplica: e.target.value === "" ? 0 : Number(e.target.value),
                            },
                          }))
                        }
                      />
                    </label>
                    <label>
                      레플리카 수
                      <input
                        type="number"
                        min={0}
                        value={formSpec.replicas}
                        onChange={(e) =>
                          setFormSpec((p) => ({
                            ...p,
                            replicas: e.target.value === "" ? 0 : Number(e.target.value),
                          }))
                        }
                      />
                    </label>
                    <label className="checkbox-label" style={{ alignSelf: "end", paddingBottom: "0.45rem" }}>
                      <input
                        type="checkbox"
                        checked={Boolean(formSpec.npu.samePcieRoot)}
                        onChange={(e) =>
                          setFormSpec((p) => ({ ...p, npu: { ...p.npu, samePcieRoot: e.target.checked } }))
                        }
                      />
                      동일 PCIe 루트 강제
                    </label>
                  </div>
                </fieldset>

                <fieldset className="fieldset">
                  <legend>vLLM 엔진 · 연속 배치 · 병렬화</legend>
                  <div className="fieldset-grid" style={{ gap: "0.65rem" }}>
                    <label>
                      실행 백엔드 (modelImpl)
                      <select
                        value={formSpec.engine.modelImpl ?? "transformers"}
                        onChange={(e) => handleModelImplChange(e.target.value)}
                      >
                        <option value="transformers">transformers (ATOM / 풀링)</option>
                        <option value="vllm">vllm (RBLN-CR13 전용)</option>
                      </select>
                    </label>
                    <label>
                      최대 컨텍스트 길이 (maxModelLen)
                      <input
                        type="number"
                        min={1}
                        value={formSpec.engine.maxModelLen}
                        onChange={(e) =>
                          updateEngine({ maxModelLen: e.target.value === "" ? 0 : Number(e.target.value) })
                        }
                      />
                    </label>
                    <label>
                      KV 블록 크기 (blockSize)
                      <input
                        type="number"
                        placeholder="2의 거듭제곱 (예: 4096)"
                        value={formSpec.engine.blockSize ?? ""}
                        onChange={(e) =>
                          updateEngine({ blockSize: e.target.value === "" ? null : Number(e.target.value) })
                        }
                      />
                    </label>
                    <label>
                      최대 배치 토큰 (maxNumBatchedTokens)
                      <input
                        type="number"
                        value={formSpec.engine.maxNumBatchedTokens ?? ""}
                        onChange={(e) =>
                          updateEngine({
                            maxNumBatchedTokens: e.target.value === "" ? null : Number(e.target.value),
                          })
                        }
                      />
                    </label>
                    <label>
                      최대 동시 시퀀스 (maxNumSeqs)
                      <input
                        type="number"
                        value={formSpec.engine.maxNumSeqs ?? ""}
                        onChange={(e) =>
                          updateEngine({ maxNumSeqs: e.target.value === "" ? null : Number(e.target.value) })
                        }
                      />
                    </label>
                  </div>

                  {showParallelism && (
                    <div className="subcard" style={{ margin: "0.25rem 0 0" }}>
                      <span className="action-group-label">
                        병렬화 (RBLN-CR13 + vllm: tensor × pipeline × data = 레플리카당 장치 수)
                      </span>
                      <div className="form-grid" style={{ marginTop: "0.45rem" }}>
                        <label>
                          텐서 병렬 (tensor)
                          <input
                            type="number"
                            min={1}
                            value={formSpec.engine.parallelism?.tensor ?? 1}
                            onChange={(e) =>
                              updateEngine({
                                parallelism: {
                                  tensor: e.target.value === "" ? 0 : Number(e.target.value),
                                  pipeline: formSpec.engine.parallelism?.pipeline ?? 1,
                                  data: formSpec.engine.parallelism?.data ?? 1,
                                },
                              })
                            }
                          />
                        </label>
                        <label>
                          파이프라인 병렬 (pipeline)
                          <input
                            type="number"
                            min={1}
                            value={formSpec.engine.parallelism?.pipeline ?? 1}
                            onChange={(e) =>
                              updateEngine({
                                parallelism: {
                                  tensor: formSpec.engine.parallelism?.tensor ?? 1,
                                  pipeline: e.target.value === "" ? 0 : Number(e.target.value),
                                  data: formSpec.engine.parallelism?.data ?? 1,
                                },
                              })
                            }
                          />
                        </label>
                        <label>
                          데이터 병렬 (data)
                          <input
                            type="number"
                            min={1}
                            value={formSpec.engine.parallelism?.data ?? 1}
                            onChange={(e) =>
                              updateEngine({
                                parallelism: {
                                  tensor: formSpec.engine.parallelism?.tensor ?? 1,
                                  pipeline: formSpec.engine.parallelism?.pipeline ?? 1,
                                  data: e.target.value === "" ? 0 : Number(e.target.value),
                                },
                              })
                            }
                          />
                        </label>
                      </div>
                    </div>
                  )}
                </fieldset>

                <fieldset className="fieldset">
                  <legend>KV 캐시 · 오프로딩</legend>
                  <div className="fieldset-grid" style={{ gap: "0.65rem" }}>
                    <label>
                      KV 데이터 타입
                      <select
                        value={kv?.dtype ?? "auto"}
                        onChange={(e) => updateKvCache({ dtype: e.target.value })}
                      >
                        <option value="auto">auto</option>
                        <option value="fp8">fp8 (RBLN-CR13 + vllm 전용)</option>
                      </select>
                    </label>
                    <label>
                      NPU 메모리 이용률 (0~1)
                      <input
                        placeholder="예: 0.85 (비우면 기본값)"
                        value={gpuUtilText}
                        onChange={(e) => setGpuUtilText(e.target.value)}
                      />
                    </label>
                  </div>

                  <label className="checkbox-label">
                    <input
                      type="checkbox"
                      checked={Boolean(kv?.prefixCaching)}
                      onChange={(e) =>
                        updateKvCache({
                          prefixCaching: e.target.checked,
                          subBlockSize: e.target.checked ? (kv?.subBlockSize ?? 512) : null,
                          prefixMatchUnit: e.target.checked ? (kv?.prefixMatchUnit ?? null) : null,
                        })
                      }
                    />
                    프리픽스 캐싱 활성화 (--enable-prefix-caching)
                  </label>

                  {kv?.prefixCaching && (
                    <div className="fieldset-grid" style={{ gap: "0.65rem" }}>
                      <label>
                        서브 블록 크기 (subBlockSize)
                        <input
                          type="number"
                          value={kv.subBlockSize ?? ""}
                          onChange={(e) =>
                            updateKvCache({
                              subBlockSize: e.target.value === "" ? null : Number(e.target.value),
                            })
                          }
                        />
                      </label>
                      <label>
                        프리픽스 매칭 단위 (prefixMatchUnit)
                        <input
                          type="number"
                          placeholder="하이브리드 모델 전용"
                          value={kv.prefixMatchUnit ?? ""}
                          onChange={(e) =>
                            updateKvCache({
                              prefixMatchUnit: e.target.value === "" ? null : Number(e.target.value),
                            })
                          }
                        />
                      </label>
                    </div>
                  )}

                  <label>
                    KV 오프로딩 티어 (lmcache-rbln)
                    <select
                      value={offloadTier}
                      onChange={(e) => {
                        const tier = e.target.value;
                        updateKvCache({
                          offload:
                            tier === "none"
                              ? null
                              : {
                                  tier,
                                  cpuMaxGb: tier === "cpu" ? (kv?.offload?.cpuMaxGb ?? 16) : null,
                                  rdsMaxChunks: tier === "rds" ? (kv?.offload?.rdsMaxChunks ?? 1000) : null,
                                  rdsBufferSizeMb: tier === "rds" ? (kv?.offload?.rdsBufferSizeMb ?? 2048) : null,
                                },
                        });
                      }}
                    >
                      <option value="none">none (오프로딩 안 함)</option>
                      <option value="cpu">cpu (로컬 메모리 오프로딩)</option>
                      <option value="rds">rds (PCIe NVMe 직결 오프로딩)</option>
                    </select>
                  </label>

                  {offloadTier === "cpu" && (
                    <label>
                      CPU 캐시 상한 (GiB)
                      <input
                        type="number"
                        min={1}
                        value={kv?.offload?.cpuMaxGb ?? ""}
                        onChange={(e) =>
                          updateKvCache({
                            offload: {
                              tier: "cpu",
                              cpuMaxGb: e.target.value === "" ? null : Number(e.target.value),
                            },
                          })
                        }
                      />
                    </label>
                  )}

                  {offloadTier === "rds" && (
                    <div className="fieldset-grid" style={{ gap: "0.65rem" }}>
                      <label>
                        RDS 최대 청크
                        <input
                          type="number"
                          value={kv?.offload?.rdsMaxChunks ?? ""}
                          onChange={(e) =>
                            updateKvCache({
                              offload: {
                                tier: "rds",
                                rdsMaxChunks: e.target.value === "" ? null : Number(e.target.value),
                                rdsBufferSizeMb: kv?.offload?.rdsBufferSizeMb ?? null,
                              },
                            })
                          }
                        />
                      </label>
                      <label>
                        RDS 버퍼 크기 (MiB)
                        <input
                          type="number"
                          value={kv?.offload?.rdsBufferSizeMb ?? ""}
                          onChange={(e) =>
                            updateKvCache({
                              offload: {
                                tier: "rds",
                                rdsMaxChunks: kv?.offload?.rdsMaxChunks ?? null,
                                rdsBufferSizeMb: e.target.value === "" ? null : Number(e.target.value),
                              },
                            })
                          }
                        />
                      </label>
                    </div>
                  )}
                </fieldset>

                <fieldset className="fieldset">
                  <legend>컴파일 캐시 · Pod 리소스{hasImageModality ? " · VLM 한도" : ""}</legend>
                  <div className="fieldset-grid" style={{ gap: "0.65rem" }}>
                    <label>
                      컴파일 캐시 크기
                      <input
                        value={formSpec.compileCache.size}
                        placeholder="예: 50Gi"
                        onChange={(e) =>
                          setFormSpec((p) => ({
                            ...p,
                            compileCache: { ...p.compileCache, size: e.target.value },
                          }))
                        }
                      />
                    </label>
                    <label>
                      스토리지 클래스 (선택)
                      <input
                        value={formSpec.compileCache.storageClassName ?? ""}
                        placeholder="RWX 스토리지 클래스"
                        onChange={(e) =>
                          setFormSpec((p) => ({
                            ...p,
                            compileCache: {
                              ...p.compileCache,
                              storageClassName: e.target.value.trim() || null,
                            },
                          }))
                        }
                      />
                    </label>
                    <label>
                      Pod CPU (선택)
                      <input
                        value={formSpec.resources?.cpu ?? ""}
                        placeholder="예: 8"
                        onChange={(e) => {
                          const cpu = e.target.value.trim() || null;
                          const memoryGb = formSpec.resources?.memoryGb ?? null;
                          setFormSpec((p) => ({
                            ...p,
                            resources: cpu === null && memoryGb === null ? null : { cpu, memoryGb },
                          }));
                        }}
                      />
                    </label>
                    <label>
                      Pod 메모리 (GiB, 선택)
                      <input
                        type="number"
                        value={formSpec.resources?.memoryGb ?? ""}
                        placeholder="CPU 오프로딩 시 필수"
                        onChange={(e) => {
                          const memoryGb = e.target.value === "" ? null : Number(e.target.value);
                          const cpu = formSpec.resources?.cpu ?? null;
                          setFormSpec((p) => ({
                            ...p,
                            resources: cpu === null && memoryGb === null ? null : { cpu, memoryGb },
                          }));
                        }}
                      />
                    </label>
                  </div>

                  {hasImageModality && (
                    <div className="form-grid">
                      <label>
                        최대 이미지 수
                        <input
                          type="number"
                          value={formSpec.engine.mmLimits?.maxImages ?? ""}
                          onChange={(e) => {
                            const v = e.target.value === "" ? null : Number(e.target.value);
                            updateEngine({
                              mmLimits:
                                v === null
                                  ? null
                                  : {
                                      maxImages: v,
                                      maxImageBytes: formSpec.engine.mmLimits?.maxImageBytes ?? 10_485_760,
                                      maxPixels: formSpec.engine.mmLimits?.maxPixels ?? 4_194_304,
                                    },
                            });
                          }}
                        />
                      </label>
                      <label>
                        최대 이미지 바이트
                        <input
                          type="number"
                          value={formSpec.engine.mmLimits?.maxImageBytes ?? ""}
                          onChange={(e) => {
                            if (!formSpec.engine.mmLimits) return;
                            updateEngine({
                              mmLimits: {
                                ...formSpec.engine.mmLimits,
                                maxImageBytes: Number(e.target.value || 0),
                              },
                            });
                          }}
                        />
                      </label>
                      <label>
                        최대 픽셀 수
                        <input
                          type="number"
                          value={formSpec.engine.mmLimits?.maxPixels ?? ""}
                          onChange={(e) => {
                            if (!formSpec.engine.mmLimits) return;
                            updateEngine({
                              mmLimits: {
                                ...formSpec.engine.mmLimits,
                                maxPixels: Number(e.target.value || 0),
                              },
                            });
                          }}
                        />
                      </label>
                    </div>
                  )}
                </fieldset>

                <fieldset className="fieldset">
                  <legend>확장 옵션 · 추가 vLLM 인자 · 고급 JSON</legend>
                  <div className="fieldset-grid" style={{ gap: "0.65rem" }}>
                    <label>
                      배치 모드 (placement.mode)
                      <select
                        value={formSpec.placement?.mode ?? "manual"}
                        onChange={(e) => {
                          const mode = e.target.value;
                          setFormSpec((p) => ({
                            ...p,
                            engine: {
                              ...p.engine,
                              parallelism: mode === "auto" ? null : p.engine.parallelism,
                            },
                            placement:
                              mode === "manual"
                                ? null
                                : {
                                    mode: "auto",
                                    objective: "throughput",
                                    maxReplicas: null,
                                    profile: {
                                      paramsB: 7,
                                      weightDtype: "bf16",
                                      kvBytesPerToken: 65536,
                                      minConcurrentSeqs: 1,
                                    },
                                    slo: null,
                                  },
                          }));
                        }}
                      >
                        <option value="manual">manual (수동 지정)</option>
                        <option value="auto">auto (재고 기반 자동 배치)</option>
                      </select>
                    </label>
                    {isAutoPlacement && (
                      <label>
                        배치 목표 (objective)
                        <select
                          value={formSpec.placement?.objective ?? "throughput"}
                          onChange={(e) =>
                            setFormSpec((p) => ({
                              ...p,
                              placement: p.placement ? { ...p.placement, objective: e.target.value } : null,
                            }))
                          }
                        >
                          <option value="throughput">throughput (처리량 우선)</option>
                          <option value="latency">latency (지연 우선)</option>
                        </select>
                      </label>
                    )}
                  </div>

                  {isAutoPlacement && formSpec.placement?.profile && (
                    <div className="fieldset-grid" style={{ gap: "0.65rem" }}>
                      <label>
                        파라미터 수 (십억, paramsB)
                        <input
                          type="number"
                          step="any"
                          value={formSpec.placement.profile.paramsB}
                          onChange={(e) =>
                            setFormSpec((p) => ({
                              ...p,
                              placement: p.placement?.profile
                                ? {
                                    ...p.placement,
                                    profile: { ...p.placement.profile, paramsB: Number(e.target.value || 0) },
                                  }
                                : p.placement,
                            }))
                          }
                        />
                      </label>
                      <label>
                        가중치 dtype
                        <select
                          value={formSpec.placement.profile.weightDtype}
                          onChange={(e) =>
                            setFormSpec((p) => ({
                              ...p,
                              placement: p.placement?.profile
                                ? {
                                    ...p.placement,
                                    profile: { ...p.placement.profile, weightDtype: e.target.value },
                                  }
                                : p.placement,
                            }))
                          }
                        >
                          <option value="fp16">fp16</option>
                          <option value="bf16">bf16</option>
                          <option value="int8">int8</option>
                          <option value="fp8">fp8</option>
                        </select>
                      </label>
                      <label>
                        토큰당 KV 바이트
                        <input
                          type="number"
                          value={formSpec.placement.profile.kvBytesPerToken}
                          onChange={(e) =>
                            setFormSpec((p) => ({
                              ...p,
                              placement: p.placement?.profile
                                ? {
                                    ...p.placement,
                                    profile: {
                                      ...p.placement.profile,
                                      kvBytesPerToken: Number(e.target.value || 0),
                                    },
                                  }
                                : p.placement,
                            }))
                          }
                        />
                      </label>
                      <label>
                        최대 레플리카 상한 (선택)
                        <input
                          type="number"
                          value={formSpec.placement.maxReplicas ?? ""}
                          onChange={(e) =>
                            setFormSpec((p) => ({
                              ...p,
                              placement: p.placement
                                ? {
                                    ...p.placement,
                                    maxReplicas: e.target.value === "" ? null : Number(e.target.value),
                                  }
                                : null,
                            }))
                          }
                        />
                      </label>
                    </div>
                  )}

                  <label>
                    추가 vLLM 인자 (extraArgs)
                    <textarea
                      rows={2}
                      spellCheck={false}
                      className="code-editor"
                      placeholder="예: --enable-chunked-prefill --trust-remote-code"
                      value={extraArgsText}
                      onChange={(e) => setExtraArgsText(e.target.value)}
                    />
                  </label>

                  <details>
                    <summary className="muted" style={{ cursor: "pointer" }}>
                      고급 설정: P/D 분리 JSON (disaggregation, 선택)
                    </summary>
                    <label style={{ marginTop: "0.5rem" }}>
                      P/D 분리 설정 JSON
                      <textarea
                        rows={6}
                        spellCheck={false}
                        className="code-editor"
                        placeholder="비워두면 단일(agg) 서빙으로 배포합니다"
                        value={disaggJson}
                        onChange={(e) => setDisaggJson(e.target.value)}
                      />
                    </label>
                  </details>
                </fieldset>
              </>
            ) : (
              <label>
                <span className="row-between">
                  NopsyModelSpec JSON
                  <span
                    role="status"
                    className={parsedJson.error ? "json-status json-status-error" : "json-status json-status-ok"}
                  >
                    {parsedJson.error ? `JSON 오류: ${parsedJson.error}` : "유효한 JSON"}
                  </span>
                </span>
                <textarea
                  rows={22}
                  spellCheck={false}
                  className="code-editor"
                  value={specJson}
                  onChange={(e) => setSpecJson(e.target.value)}
                />
              </label>
            )}

            {activeSpec && (
              <p className="muted">
                제품 {activeSpec.npu?.product ?? "?"} · {activeSpec.npu?.devicesPerReplica ?? "?"}칩 ×{" "}
                {activeSpec.replicas ?? "?"}레플리카 · 태스크 {activeSpec.task ?? "?"}
              </p>
            )}

            {needsScaleZeroConfirm && (
              <div className="action-group action-group-danger">
                <label>
                  `replicas: 0`은 서빙을 중단합니다. 모델명 확인
                  <input
                    value={scaleZeroConfirm}
                    onChange={(e) => setScaleZeroConfirm(e.target.value)}
                    placeholder={targetLabel || "모델명"}
                  />
                </label>
              </div>
            )}

            <div className="editor-footer">
              <div>
                {editorMode === "json" && (
                  <button
                    type="button"
                    className="btn-ghost"
                    onClick={formatSpec}
                    disabled={!parsedJson.spec}
                  >
                    JSON 정렬
                  </button>
                )}
              </div>
              <div className="btn-group">
                {editingModel && (
                  <button type="button" className="btn-ghost" onClick={resetEditor}>
                    취소
                  </button>
                )}
                <button type="submit" className="btn-primary" disabled={!canSubmit}>
                  {editingModel ? "스펙 저장" : "CR 생성"}
                </button>
              </div>
            </div>
          </form>
        </section>
      </div>
    </section>
  );
}

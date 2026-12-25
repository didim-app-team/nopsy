import { useEffect, useState, type FormEvent } from "react";
import { adminApi, type Schemas } from "../api/client";
import { ErrorBanner } from "../components/ErrorBanner";

const DEFAULT_SPEC: Schemas["NopsyModelSpecSchema"] = {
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
    kvCache: null,
    mmLimits: null,
    extraArgs: [],
  },
  compileCache: { storageClassName: null, size: "50Gi" },
  resources: null,
  disaggregation: null,
  placement: null,
};

export function ModelsView() {
  const [models, setModels] = useState<Schemas["NopsyModelItem"][]>([]);
  const [catalog, setCatalog] = useState<Schemas["CatalogModelSchema"][]>([]);
  const [error, setError] = useState<unknown>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Per-model delete/scale-zero confirmation & manual move input
  const [confirmInputs, setConfirmInputs] = useState<Record<string, string>>({});
  const [moveInputs, setMoveInputs] = useState<Record<string, string>>({});

  // Create/Edit JSON editor
  const [newName, setNewName] = useState("");
  const [specJson, setSpecJson] = useState(() => JSON.stringify(DEFAULT_SPEC, null, 2));
  const [editingModel, setEditingModel] = useState<Schemas["NopsyModelItem"] | null>(null);
  const [scaleZeroConfirm, setScaleZeroConfirm] = useState("");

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
    let parsed: Schemas["NopsyModelSpecSchema"];
    try {
      parsed = JSON.parse(specJson) as Schemas["NopsyModelSpecSchema"];
    } catch (parseErr) {
      setError(`JSON 문법 오류: ${String(parseErr)}`);
      return;
    }

    const targetName = editingModel ? editingModel.name : newName.trim();
    const confirmVal = parsed.replicas === 0 ? scaleZeroConfirm.trim() : null;

    try {
      if (editingModel) {
        await adminApi.updateModel(
          editingModel.name,
          { spec: parsed, confirm: confirmVal },
          editingModel.resource_version,
        );
        setNotice(`모델 '${editingModel.name}' 스펙이 갱신되었습니다.`);
        setEditingModel(null);
      } else {
        await adminApi.createModel({ name: targetName, spec: parsed, confirm: confirmVal });
        setNotice(`모델 '${targetName}' CR이 생성되었습니다.`);
        setNewName("");
      }
      setScaleZeroConfirm("");
      await load();
    } catch (err) {
      setError(err);
    }
  };

  return (
    <section className="view-section">
      <h2>NopsyModel 선언형 모델 관리</h2>
      <ErrorBanner error={error} onDismiss={() => setError(null)} />
      {notice && <div className="banner banner-ok">{notice}</div>}

      <p className="muted">
        활성 카탈로그 등록 모델: {catalog.map((c) => `${c.name} (${c.task})`).join(", ") || "없음"}
      </p>

      {models.map((m) => {
        const pl = m.status?.placement;
        const typedConfirm = confirmInputs[m.name] ?? "";
        const canDelete = typedConfirm === m.name;

        return (
          <div key={m.name} className="card" data-testid={`model-card-${m.name}`}>
            <div className="row-between">
              <div>
                <h3>
                  {m.name} <span className="muted">({m.spec.servedModelName})</span>
                </h3>
                <p className="muted">
                  제품: {m.spec.npu.product} ({m.spec.npu.devicesPerReplica}칩 × {m.spec.replicas}레플리카) | 태스크:{" "}
                  {m.spec.task} | 카탈로그 등재: {m.in_catalog ? "예" : "아니오"}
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

            <div className="action-bar">
              <button
                type="button"
                className="btn-secondary"
                onClick={() => {
                  setEditingModel(m);
                  setSpecJson(JSON.stringify(m.spec, null, 2));
                }}
              >
                스펙 편집
              </button>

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
        );
      })}

      <form className="card" onSubmit={handleSubmitSpec}>
        <h3>{editingModel ? `모델 수정: ${editingModel.name}` : "새 NopsyModel 생성"}</h3>
        {!editingModel && (
          <label style={{ display: "block", marginBottom: "0.75rem" }}>
            CR 이름 (metadata.name)
            <input
              value={newName}
              onChange={(e) => setNewName(e.target.value)}
              placeholder="qwen25-7b"
              required
            />
          </label>
        )}
        <label style={{ display: "block", marginBottom: "0.75rem" }}>
          NopsyModelSpec JSON
          <textarea
            rows={12}
            className="code-editor"
            value={specJson}
            onChange={(e) => setSpecJson(e.target.value)}
          />
        </label>
        <label style={{ display: "block", marginBottom: "0.75rem" }}>
          `replicas: 0` 적용 시 모델명 확인 입력
          <input
            value={scaleZeroConfirm}
            onChange={(e) => setScaleZeroConfirm(e.target.value)}
            placeholder={editingModel ? editingModel.name : newName || "모델명"}
          />
        </label>
        <div className="btn-group">
          <button type="submit" className="btn-primary">
            {editingModel ? "스펙 저장" : "CR 생성"}
          </button>
          {editingModel && (
            <button
              type="button"
              className="btn-ghost"
              onClick={() => setEditingModel(null)}
            >
              취소
            </button>
          )}
        </div>
      </form>
    </section>
  );
}

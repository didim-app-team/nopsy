import { useEffect, useState } from "react";
import { adminApi, type Schemas } from "../api/client";
import { ErrorBanner } from "../components/ErrorBanner";
import { PageHeader } from "../components/PageHeader";

export function VirtualModelsView() {
  const [items, setItems] = useState<Schemas["VirtualModelSchema"][]>([]);
  const [resourceVersion, setResourceVersion] = useState<string | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [savedMsg, setSavedMsg] = useState<string | null>(null);
  const [baseline, setBaseline] = useState("[]");
  const dirty = JSON.stringify(items) !== baseline;

  const load = async () => {
    setError(null);
    try {
      const res = await adminApi.getVirtualModels();
      setItems(res.virtual_models);
      setBaseline(JSON.stringify(res.virtual_models));
      setResourceVersion(res.resource_version ?? null);
    } catch (err) {
      setError(err);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const addVirtualModel = () => {
    setItems((prev) => [
      ...prev,
      {
        name: `vm-${prev.length + 1}`,
        task: "chat",
        max_fallback_attempts: 2,
        rules: [],
        default_targets: [{ model: "", tier: 0, weight: 1 }],
      },
    ]);
  };

  const updateItem = (idx: number, patch: Partial<Schemas["VirtualModelSchema"]>) => {
    setItems((prev) => prev.map((it, i) => (i === idx ? { ...it, ...patch } : it)));
  };

  const handleSave = async () => {
    setError(null);
    setSavedMsg(null);
    try {
      const res = await adminApi.putVirtualModels({ virtual_models: items }, resourceVersion);
      setItems(res.virtual_models);
      setBaseline(JSON.stringify(res.virtual_models));
      setResourceVersion(res.resource_version ?? null);
      setSavedMsg("가상 모델 라우팅 설정이 저장되었습니다.");
    } catch (err) {
      setError(err);
    }
  };

  return (
    <section className="view-section">
      <PageHeader
        title="가상 모델 라우팅 (virtual_models.yaml)"
        description="요청 모델명을 실제 모델 타깃(tier·weight)으로 라우팅하고 폴백 순서를 정합니다."
        meta={
          <>
            {dirty && <span className="badge badge-warn">저장되지 않은 변경</span>}{" "}
            resourceVersion: {resourceVersion ?? "-"}
          </>
        }
        actions={
          <>
            <button type="button" className="btn-secondary" onClick={addVirtualModel}>
              + 가상 모델 추가
            </button>
            {dirty && (
              <button type="button" className="btn-ghost" onClick={() => void load()}>
                되돌리기
              </button>
            )}
            <button type="button" className="btn-primary" onClick={() => void handleSave()}>
              가상 모델 저장
            </button>
          </>
        }
      />

      <ErrorBanner error={error} onDismiss={() => setError(null)} />
      {savedMsg && <div className="banner banner-ok">{savedMsg}</div>}

      {items.length === 0 && (
        <div className="card muted">정의된 가상 모델이 없습니다. "+ 가상 모델 추가"로 시작하세요.</div>
      )}
      {items.map((vm, idx) => (
        <div key={idx} className="card">
          <div className="card-header">
            <h3>
              {vm.name || "(이름 없음)"} <span className="badge badge-ok">{vm.task}</span>
            </h3>
            <button
              type="button"
              className="btn-danger"
              onClick={() => setItems((prev) => prev.filter((_, i) => i !== idx))}
            >
              제거
            </button>
          </div>
          <div className="form-grid">
            <label>
              가상 모델 이름
              <input
                aria-label={`가상 모델 이름 ${idx}`}
                value={vm.name}
                onChange={(e) => updateItem(idx, { name: e.target.value })}
              />
            </label>
            <label>
              태스크
              <select
                value={vm.task}
                onChange={(e) =>
                  updateItem(idx, { task: e.target.value as Schemas["TaskSchema"] })
                }
              >
                <option value="chat">chat</option>
                <option value="embedding">embedding</option>
                <option value="rerank">rerank</option>
                <option value="audio_transcription">audio_transcription</option>
              </select>
            </label>
            <label>
              최대 폴백 시도
              <input
                type="number"
                value={vm.max_fallback_attempts}
                onChange={(e) =>
                  updateItem(idx, { max_fallback_attempts: Number(e.target.value) })
                }
              />
            </label>
          </div>

          <h4 className="subsection-title">기본 타깃 (default_targets)</h4>
          {vm.default_targets.map((t, tIdx) => (
            <div key={tIdx} className="form-grid" style={{ marginBottom: "0.5rem" }}>
              <label>
                타깃 모델명
                <input
                  value={t.model}
                  onChange={(e) => {
                    const nextTargets = vm.default_targets.map((cur, ci) =>
                      ci === tIdx ? { ...cur, model: e.target.value } : cur,
                    );
                    updateItem(idx, { default_targets: nextTargets });
                  }}
                />
              </label>
              <label>
                Tier
                <input
                  type="number"
                  value={t.tier}
                  onChange={(e) => {
                    const nextTargets = vm.default_targets.map((cur, ci) =>
                      ci === tIdx ? { ...cur, tier: Number(e.target.value) } : cur,
                    );
                    updateItem(idx, { default_targets: nextTargets });
                  }}
                />
              </label>
              <label>
                Weight
                <input
                  type="number"
                  value={t.weight}
                  onChange={(e) => {
                    const nextTargets = vm.default_targets.map((cur, ci) =>
                      ci === tIdx ? { ...cur, weight: Number(e.target.value) } : cur,
                    );
                    updateItem(idx, { default_targets: nextTargets });
                  }}
                />
              </label>
            </div>
          ))}
          <button
            type="button"
            className="btn-ghost"
            onClick={() =>
              updateItem(idx, {
                default_targets: [...vm.default_targets, { model: "", tier: 0, weight: 1 }],
              })
            }
          >
            + 기본 타깃 추가
          </button>

          {vm.rules.length > 0 && (
            <p className="muted" style={{ marginTop: "0.5rem" }}>
              규칙(rules) {vm.rules.length}개 유지 중 ({vm.rules.map((r) => r.name).join(", ")})
            </p>
          )}
        </div>
      ))}
    </section>
  );
}

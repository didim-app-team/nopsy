import { useEffect, useMemo, useState, type FormEvent } from "react";
import { adminApi, type Schemas } from "../api/client";
import { ErrorBanner } from "../components/ErrorBanner";
import { PageHeader } from "../components/PageHeader";

export function OpsView() {
  const [gwConfig, setGwConfig] = useState<Schemas["GatewayConfigResponse"] | null>(null);
  const [specsResp, setSpecsResp] = useState<Schemas["PlacementSpecsResponse"] | null>(null);
  const [specsJson, setSpecsJson] = useState("[]");
  const [specsBaseline, setSpecsBaseline] = useState("[]");
  const [defragResp, setDefragResp] = useState<Schemas["PlacementDefragResponse"] | null>(null);
  const [enabled, setEnabled] = useState(false);
  const [maxMoves, setMaxMoves] = useState("1");
  const [minAvailable, setMinAvailable] = useState("1");
  const [error, setError] = useState<unknown>(null);
  const [savedMsg, setSavedMsg] = useState<string | null>(null);

  const load = async () => {
    setError(null);
    try {
      const [gw, sp, df] = await Promise.all([
        adminApi.getGatewayConfig(),
        adminApi.getPlacementSpecs(),
        adminApi.getPlacementDefrag(),
      ]);
      setGwConfig(gw);
      setSpecsResp(sp);
      const initialSpecs = JSON.stringify(
        sp.overrides.length > 0 ? sp.overrides : sp.effective,
        null,
        2,
      );
      setSpecsJson(initialSpecs);
      setSpecsBaseline(initialSpecs);
      setDefragResp(df);
      setEnabled(df.defrag.enabled);
      setMaxMoves(String(df.defrag.maxMoves));
      setMinAvailable(String(df.defrag.minAvailable));
    } catch (err) {
      setError(err);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const parsedSpecs = useMemo(() => {
    try {
      const value: unknown = JSON.parse(specsJson);
      if (!Array.isArray(value)) return { products: null, error: "최상위는 배열이어야 합니다" };
      return { products: value as Schemas["ProductSpecSchema"][], error: null };
    } catch (err) {
      return { products: null, error: `JSON 오류: ${String(err)}` };
    }
  }, [specsJson]);
  const specsDirty = specsJson !== specsBaseline;
  const overrideCount = specsResp?.overrides?.length ?? 0;

  const formatSpecs = () => {
    if (parsedSpecs.products) setSpecsJson(JSON.stringify(parsedSpecs.products, null, 2));
  };

  const saveSpecs = async (e: FormEvent) => {
    e.preventDefault();
    setError(null);
    setSavedMsg(null);
    let parsed: Schemas["ProductSpecSchema"][];
    try {
      parsed = JSON.parse(specsJson) as Schemas["ProductSpecSchema"][];
    } catch (parseErr) {
      setError(`사양표 JSON 오류: ${String(parseErr)}`);
      return;
    }
    try {
      const res = await adminApi.putPlacementSpecs({ products: parsed }, specsResp?.resource_version);
      setSpecsResp(res);
      setSavedMsg("배치 제품 사양표(products.yaml)가 갱신되었습니다.");
      await load();
    } catch (err) {
      setError(err);
    }
  };

  const saveDefrag = async (e: FormEvent) => {
    e.preventDefault();
    setError(null);
    setSavedMsg(null);
    try {
      const res = await adminApi.putPlacementDefrag(
        {
          enabled,
          maxMoves: Number(maxMoves),
          minAvailable: Number(minAvailable),
        },
        defragResp?.resource_version,
      );
      setDefragResp(res);
      setSavedMsg("조각모음 설정(defrag.yaml)이 갱신되었습니다.");
      await load();
    } catch (err) {
      setError(err);
    }
  };

  return (
    <section className="view-section">
      <PageHeader
        title="운영 설정"
        description="조각모음 스위치, 가속기 제품 사양표, 게이트웨이 설정(읽기 전용)"
      />
      <ErrorBanner error={error} onDismiss={() => setError(null)} />
      {savedMsg && <div className="banner banner-ok">{savedMsg}</div>}

      <div className="two-col">
        <form className="card" onSubmit={saveDefrag}>
          <div className="card-header">
            <h3>무중단 조각모음 스위치 (defrag.yaml)</h3>
            <span className={`badge ${defragResp?.from_configmap ? "badge-warn" : "badge-ok"}`}>
              {defragResp?.from_configmap ? "ConfigMap 우선 적용" : "기본값"}
            </span>
          </div>
          <label className="checkbox-label" style={{ marginBottom: "0.75rem" }}>
            <input
              type="checkbox"
              checked={enabled}
              onChange={(e) => setEnabled(e.target.checked)}
            />
            자동 조각모음 이동 활성화 (enabled)
          </label>
          <div className="form-grid">
            <label>
              동시 이동 상한 (maxMoves)
              <input
                type="number"
                value={maxMoves}
                onChange={(e) => setMaxMoves(e.target.value)}
              />
            </label>
            <label>
              최소 가용 레플리카 (minAvailable)
              <input
                type="number"
                value={minAvailable}
                onChange={(e) => setMinAvailable(e.target.value)}
              />
            </label>
          </div>
          <div className="form-actions" style={{ marginTop: "0.75rem" }}>
            <button type="submit" className="btn-primary">
              조각모음 저장
            </button>
          </div>
        </form>

        <div className="card">
          <div className="card-header">
            <h3>Gateway 설정 조회</h3>
            <span className="muted">읽기 전용 · 비밀값 마스킹</span>
          </div>
          {!gwConfig?.present ? (
            <p className="muted">마운트된 gateway.yaml 파일이 없습니다.</p>
          ) : (
            <pre className="code-viewer code-viewer-scroll" data-testid="gateway-config-viewer">
              {JSON.stringify(gwConfig.config, null, 2)}
            </pre>
          )}
        </div>
      </div>

      <section className="card editor-panel-static" aria-label="제품 사양표 편집기">
        <form onSubmit={saveSpecs}>
          <div className="editor-header">
            <div>
              <span className={`badge ${overrideCount ? "badge-warn" : "badge-ok"}`}>
                {overrideCount ? `ConfigMap 오버라이드 ${overrideCount}개` : "내장 기본값"}
              </span>
              <h3>가속기 제품 사양표 (nopsy-placement-specs / products.yaml)</h3>
              <p className="muted">resourceVersion: {specsResp?.resource_version ?? "-"}</p>
            </div>
            {specsDirty && <span className="badge badge-warn">저장되지 않은 변경</span>}
          </div>

          <div className="specs-layout">
            <label>
              <span className="row-between">
                products JSON
                <span
                  role="status"
                  className={parsedSpecs.error ? "json-status json-status-error" : "json-status json-status-ok"}
                >
                  {parsedSpecs.error ?? `유효한 JSON · 제품 ${parsedSpecs.products?.length ?? 0}개`}
                </span>
              </span>
              <textarea
                rows={18}
                spellCheck={false}
                className="code-editor"
                value={specsJson}
                onChange={(e) => setSpecsJson(e.target.value)}
              />
            </label>

            <div>
              <span className="action-group-label">현재 적용 사양 (effective)</span>
              <table className="data-table" aria-label="현재 적용 사양">
                <thead>
                  <tr>
                    <th>제품</th>
                    <th>장치/카드</th>
                    <th>장치 메모리</th>
                    <th>카드 분할</th>
                    <th>dtypes</th>
                  </tr>
                </thead>
                <tbody>
                  {(specsResp?.effective ?? []).map((p) => (
                    <tr key={p.product}>
                      <td>{p.product}</td>
                      <td>{p.devicesPerCard}</td>
                      <td>{p.deviceMemoryGib} GiB</td>
                      <td>{p.allowCardSplit ? "허용" : "불가"}</td>
                      <td>{p.dtypes.join(", ")}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>

          <div className="editor-footer">
            <div className="btn-group">
              <button type="button" className="btn-ghost" onClick={formatSpecs} disabled={!parsedSpecs.products}>
                JSON 정렬
              </button>
              <button
                type="button"
                className="btn-ghost"
                onClick={() => setSpecsJson(JSON.stringify(specsResp?.defaults ?? [], null, 2))}
              >
                기본값 불러오기
              </button>
            </div>
            <div className="btn-group">
              {specsDirty && (
                <button type="button" className="btn-ghost" onClick={() => setSpecsJson(specsBaseline)}>
                  되돌리기
                </button>
              )}
              <button type="submit" className="btn-primary" disabled={!parsedSpecs.products}>
                사양표 저장
              </button>
            </div>
          </div>
        </form>
      </section>
    </section>
  );
}

import { useEffect, useState, type FormEvent } from "react";
import { adminApi, type Schemas } from "../api/client";
import { ErrorBanner } from "../components/ErrorBanner";

export function OpsView() {
  const [gwConfig, setGwConfig] = useState<Schemas["GatewayConfigResponse"] | null>(null);
  const [specsResp, setSpecsResp] = useState<Schemas["PlacementSpecsResponse"] | null>(null);
  const [specsJson, setSpecsJson] = useState("[]");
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
      setSpecsJson(
        JSON.stringify(sp.overrides.length > 0 ? sp.overrides : sp.effective, null, 2),
      );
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
      <h2>운영 설정</h2>
      <ErrorBanner error={error} onDismiss={() => setError(null)} />
      {savedMsg && <div className="banner banner-ok">{savedMsg}</div>}

      <div className="two-col">
        <form className="card" onSubmit={saveDefrag}>
          <h3>무중단 조각모음 스위치 (defrag.yaml)</h3>
          <p className="muted">
            출처: {defragResp?.from_configmap ? "ConfigMap (defrag.yaml 우선 적용)" : "기본값"}
          </p>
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
          <h3>Gateway 설정 조회 (비밀값 마스킹됨)</h3>
          {!gwConfig?.present ? (
            <p className="muted">마운트된 gateway.yaml 파일이 없습니다.</p>
          ) : (
            <pre className="code-viewer" data-testid="gateway-config-viewer">
              {JSON.stringify(gwConfig.config, null, 2)}
            </pre>
          )}
        </div>
      </div>

      <form className="card" onSubmit={saveSpecs}>
        <h3>가속기 제품 사양표 (nopsy-placement-specs / products.yaml)</h3>
        <textarea
          rows={10}
          className="code-editor"
          value={specsJson}
          onChange={(e) => setSpecsJson(e.target.value)}
        />
        <div className="form-actions" style={{ marginTop: "0.75rem" }}>
          <button type="submit" className="btn-primary">
            사양표 저장
          </button>
        </div>
      </form>
    </section>
  );
}

import { useEffect, useMemo, useState, type FormEvent } from "react";
import { adminApi, type Schemas } from "../api/client";
import { ErrorBanner } from "../components/ErrorBanner";
import { PageHeader } from "../components/PageHeader";

type ProductSpec = Schemas["ProductSpecSchema"];

const WEIGHT_DTYPES = ["fp16", "bf16", "int8", "fp8"] as const;

function cloneProducts(items: ProductSpec[]): ProductSpec[] {
  return items.map((p) => ({
    product: p.product,
    devicesPerCard: p.devicesPerCard,
    deviceMemoryGib: p.deviceMemoryGib,
    allowCardSplit: Boolean(p.allowCardSplit),
    dtypes: [...p.dtypes],
  }));
}

function isPowerOfTwo(n: number): boolean {
  return Number.isInteger(n) && n >= 1 && (n & (n - 1)) === 0;
}

function validateProducts(items: ProductSpec[]): string | null {
  const seen = new Set<string>();
  for (let i = 0; i < items.length; i += 1) {
    const s = items[i];
    const name = s.product.trim();
    if (!name) return `행 ${i + 1}: 제품명을 입력하세요`;
    if (seen.has(name)) return `행 ${i + 1}: 중복된 제품명(${name})입니다`;
    seen.add(name);
    if (!isPowerOfTwo(s.devicesPerCard)) {
      return `${name}: 카드당 장치 수는 1 이상의 2의 거듭제곱이어야 합니다`;
    }
    if (!Number.isFinite(s.deviceMemoryGib) || s.deviceMemoryGib <= 0) {
      return `${name}: 장치 메모리(GiB)는 0보다 커야 합니다`;
    }
    if (!s.dtypes || s.dtypes.length === 0) {
      return `${name}: 최소 1개 이상의 dtype을 선택하세요`;
    }
  }
  return null;
}

export function OpsView() {
  const [gwConfig, setGwConfig] = useState<Schemas["GatewayConfigResponse"] | null>(null);
  const [specsResp, setSpecsResp] = useState<Schemas["PlacementSpecsResponse"] | null>(null);
  const [editorMode, setEditorMode] = useState<"form" | "json">("form");
  const [products, setProducts] = useState<ProductSpec[]>([]);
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
      const initialItems = cloneProducts(sp.overrides.length > 0 ? sp.overrides : sp.effective);
      const initialJson = JSON.stringify(initialItems, null, 2);
      setProducts(initialItems);
      setSpecsJson(initialJson);
      setSpecsBaseline(initialJson);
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

  const formError = useMemo(() => validateProducts(products), [products]);

  const parsedSpecs = useMemo(() => {
    try {
      const value: unknown = JSON.parse(specsJson);
      if (!Array.isArray(value)) return { products: null, error: "최상위는 배열이어야 합니다" };
      return { products: value as ProductSpec[], error: null };
    } catch (err) {
      return { products: null, error: `JSON 오류: ${String(err)}` };
    }
  }, [specsJson]);

  const currentSerialized = editorMode === "form" ? JSON.stringify(products, null, 2) : specsJson;
  const specsDirty = currentSerialized !== specsBaseline;
  const overrideCount = specsResp?.overrides?.length ?? 0;

  const activeProducts = editorMode === "form" ? (formError ? null : products) : parsedSpecs.products;
  const activeStatusError = editorMode === "form" ? formError : parsedSpecs.error;

  const switchMode = (next: "form" | "json") => {
    if (next === editorMode) return;
    if (next === "json") {
      setSpecsJson(JSON.stringify(products, null, 2));
      setEditorMode("json");
    } else if (parsedSpecs.products) {
      setProducts(cloneProducts(parsedSpecs.products));
      setEditorMode("form");
    }
  };

  const formatSpecs = () => {
    if (parsedSpecs.products) setSpecsJson(JSON.stringify(parsedSpecs.products, null, 2));
  };

  const loadDefaults = () => {
    const defs = cloneProducts(specsResp?.defaults ?? []);
    setProducts(defs);
    setSpecsJson(JSON.stringify(defs, null, 2));
  };

  const revertSpecs = () => {
    try {
      const base = JSON.parse(specsBaseline) as ProductSpec[];
      setProducts(cloneProducts(base));
    } catch {
      // baseline is always serialized from valid items
    }
    setSpecsJson(specsBaseline);
  };

  const updateRow = (idx: number, patch: Partial<ProductSpec>) => {
    setProducts((prev) => prev.map((row, i) => (i === idx ? { ...row, ...patch } : row)));
  };

  const toggleDtype = (idx: number, dt: string, checked: boolean) => {
    setProducts((prev) =>
      prev.map((row, i) => {
        if (i !== idx) return row;
        const next = checked
          ? row.dtypes.includes(dt)
            ? row.dtypes
            : [...row.dtypes, dt]
          : row.dtypes.filter((x) => x !== dt);
        return { ...row, dtypes: next };
      }),
    );
  };

  const addProductRow = () => {
    setProducts((prev) => [
      ...prev,
      {
        product: "",
        devicesPerCard: 1,
        deviceMemoryGib: 16,
        allowCardSplit: false,
        dtypes: ["bf16"],
      },
    ]);
  };

  const removeProductRow = (idx: number) => {
    setProducts((prev) => prev.filter((_, i) => i !== idx));
  };

  const saveSpecs = async (e: FormEvent) => {
    e.preventDefault();
    setError(null);
    setSavedMsg(null);
    if (!activeProducts || activeStatusError) {
      setError(activeStatusError ?? "사양표 입력을 확인하세요.");
      return;
    }
    try {
      const res = await adminApi.putPlacementSpecs({ products: activeProducts }, specsResp?.resource_version);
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
            <div className="btn-group">
              {specsDirty && <span className="badge badge-warn">저장되지 않은 변경</span>}
              <div className="segmented" role="group" aria-label="사양표 편집 방식">
                <button
                  type="button"
                  className={`segmented-btn${editorMode === "form" ? " segmented-btn-active" : ""}`}
                  disabled={editorMode === "json" && parsedSpecs.error !== null}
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
          </div>

          <div className="specs-layout">
            <div>
              <div className="row-between" style={{ marginBottom: "0.5rem" }}>
                <span className="action-group-label">
                  {editorMode === "form" ? "제품 사양 편집 (폼)" : "products JSON"}
                </span>
                <span
                  role="status"
                  className={activeStatusError ? "json-status json-status-error" : "json-status json-status-ok"}
                >
                  {activeStatusError ??
                    (editorMode === "form"
                      ? `유효한 사양표 · 제품 ${products.length}개`
                      : `유효한 JSON · 제품 ${parsedSpecs.products?.length ?? 0}개`)}
                </span>
              </div>

              {editorMode === "form" ? (
                <div style={{ display: "flex", flexDirection: "column", gap: "0.65rem" }}>
                  {products.map((row, idx) => (
                    <div key={idx} className="subcard" style={{ margin: 0 }}>
                      <div className="form-grid">
                        <label>
                          제품명
                          <input
                            aria-label={`제품명 ${idx}`}
                            placeholder="예: RBLN-CR13"
                            value={row.product}
                            onChange={(e) => updateRow(idx, { product: e.target.value })}
                          />
                        </label>
                        <label>
                          카드당 장치 수
                          <input
                            aria-label={`카드당 장치 수 ${idx}`}
                            type="number"
                            min={1}
                            value={row.devicesPerCard}
                            onChange={(e) =>
                              updateRow(idx, {
                                devicesPerCard: e.target.value === "" ? 0 : Number(e.target.value),
                              })
                            }
                          />
                        </label>
                        <label>
                          장치 메모리 (GiB)
                          <input
                            aria-label={`장치 메모리 GiB ${idx}`}
                            type="number"
                            step="any"
                            min={1}
                            value={row.deviceMemoryGib}
                            onChange={(e) =>
                              updateRow(idx, {
                                deviceMemoryGib: e.target.value === "" ? 0 : Number(e.target.value),
                              })
                            }
                          />
                        </label>
                      </div>
                      <div className="row-between" style={{ marginTop: "0.6rem", flexWrap: "wrap" }}>
                        <div className="action-bar">
                          <label className="checkbox-label">
                            <input
                              aria-label={`카드 분할 허용 ${idx}`}
                              type="checkbox"
                              checked={Boolean(row.allowCardSplit)}
                              onChange={(e) => updateRow(idx, { allowCardSplit: e.target.checked })}
                            />
                            카드 분할 허용
                          </label>
                          <span className="muted" style={{ marginLeft: "0.35rem" }}>
                            dtypes:
                          </span>
                          {WEIGHT_DTYPES.map((dt) => (
                            <label key={dt} className="checkbox-label">
                              <input
                                aria-label={`dtype ${idx} ${dt}`}
                                type="checkbox"
                                checked={row.dtypes.includes(dt)}
                                onChange={(e) => toggleDtype(idx, dt, e.target.checked)}
                              />
                              {dt}
                            </label>
                          ))}
                        </div>
                        <button
                          type="button"
                          className="btn-danger"
                          aria-label={`제품 제거 ${idx}`}
                          onClick={() => removeProductRow(idx)}
                        >
                          제거
                        </button>
                      </div>
                    </div>
                  ))}
                  <div>
                    <button type="button" className="btn-secondary" onClick={addProductRow}>
                      + 제품 추가
                    </button>
                  </div>
                </div>
              ) : (
                <label>
                  <span className="muted" style={{ position: "absolute", left: "-9999px" }}>
                    products JSON
                  </span>
                  <textarea
                    aria-label="products JSON"
                    rows={18}
                    spellCheck={false}
                    className="code-editor"
                    value={specsJson}
                    onChange={(e) => setSpecsJson(e.target.value)}
                  />
                </label>
              )}
            </div>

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
              {editorMode === "json" && (
                <button type="button" className="btn-ghost" onClick={formatSpecs} disabled={!parsedSpecs.products}>
                  JSON 정렬
                </button>
              )}
              <button type="button" className="btn-ghost" onClick={loadDefaults}>
                기본값 불러오기
              </button>
            </div>
            <div className="btn-group">
              {specsDirty && (
                <button type="button" className="btn-ghost" onClick={revertSpecs}>
                  되돌리기
                </button>
              )}
              <button type="submit" className="btn-primary" disabled={!activeProducts || activeStatusError !== null}>
                사양표 저장
              </button>
            </div>
          </div>
        </form>
      </section>
    </section>
  );
}

import { useEffect, useState, type FormEvent } from "react";
import { adminApi, type Schemas } from "../api/client";
import { ErrorBanner } from "../components/ErrorBanner";
import { PageHeader } from "../components/PageHeader";

export function KeysView() {
  const [keys, setKeys] = useState<Schemas["KeyView"][]>([]);
  const [resourceVersion, setResourceVersion] = useState<string | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [issuedToken, setIssuedToken] = useState<{ keyId: string; token: string } | null>(null);

  // Create form state
  const [keyId, setKeyId] = useState("");
  const [tenantId, setTenantId] = useState("");
  const [allowedModels, setAllowedModels] = useState("exaone-3.5-32b");
  const [rpmLimit, setRpmLimit] = useState("60");
  const [tpmLimit, setTpmLimit] = useState("100000");
  const [maxStreams, setMaxStreams] = useState("4");
  const [dailyBudget, setDailyBudget] = useState("");
  const [semanticCache, setSemanticCache] = useState(false);

  // Inline edit state
  const [editingKey, setEditingKey] = useState<string | null>(null);
  const [editRpm, setEditRpm] = useState("");
  const [editBudget, setEditBudget] = useState("");

  const load = async () => {
    try {
      const res = await adminApi.listKeys();
      setKeys(res.keys);
      setResourceVersion(res.resource_version ?? null);
    } catch (err) {
      setError(err);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const handleCreate = async (e: FormEvent) => {
    e.preventDefault();
    setError(null);
    try {
      const models = allowedModels
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      const res = await adminApi.createKey(
        {
          key_id: keyId.trim() || null,
          tenant_id: tenantId.trim(),
          allowed_models: models,
          rpm_limit: Number(rpmLimit),
          tpm_limit: Number(tpmLimit),
          max_concurrent_streams: Number(maxStreams),
          daily_token_budget: dailyBudget.trim() ? Number(dailyBudget) : null,
          semantic_cache_enabled: semanticCache,
        },
        resourceVersion,
      );
      setIssuedToken({ keyId: res.key.key_id, token: res.token });
      setResourceVersion(res.resource_version);
      setKeyId("");
      setTenantId("");
      await load();
    } catch (err) {
      setError(err);
    }
  };

  const handleRotate = async (id: string) => {
    setError(null);
    try {
      const res = await adminApi.rotateKey(id, resourceVersion);
      setIssuedToken({ keyId: res.key.key_id, token: res.token });
      setResourceVersion(res.resource_version);
      await load();
    } catch (err) {
      setError(err);
    }
  };

  const handleDelete = async (id: string) => {
    setError(null);
    try {
      const res = await adminApi.deleteKey(id, resourceVersion);
      setResourceVersion(res.resource_version);
      await load();
    } catch (err) {
      setError(err);
    }
  };

  const handleSavePatch = async (id: string) => {
    setError(null);
    try {
      const res = await adminApi.patchKey(
        id,
        {
          rpm_limit: Number(editRpm),
          daily_token_budget: editBudget.trim() === "" ? 0 : Number(editBudget),
        },
        resourceVersion,
      );
      setResourceVersion(res.resource_version ?? null);
      setEditingKey(null);
      await load();
    } catch (err) {
      setError(err);
    }
  };

  return (
    <section className="view-section">
      <PageHeader
        title="VirtualKey 관리"
        description="테넌트별 가상 키 발급·한도·예산 관리. 평문 토큰은 발급 직후 1회만 표시됩니다."
        meta={resourceVersion ? `resourceVersion: ${resourceVersion}` : undefined}
      />
      <ErrorBanner error={error} onDismiss={() => setError(null)} />

      {issuedToken && (
        <div role="dialog" aria-label="발급된 토큰" className="modal-backdrop">
          <div className="modal-card">
            <h3>새 키 토큰 발급 완료 ({issuedToken.keyId})</h3>
            <p className="muted">
              아래 평문 Bearer 토큰은 서버에 해시로만 저장되므로 이 창을 닫으면 다시 조회할 수 없습니다.
            </p>
            <pre className="token-box" data-testid="one-time-token">
              {issuedToken.token}
            </pre>
            <div className="form-actions">
              <button
                type="button"
                className="btn-primary"
                onClick={() => setIssuedToken(null)}
              >
                확인했습니다 (닫기)
              </button>
            </div>
          </div>
        </div>
      )}

      <div className="workspace-layout">
        <section className="card" aria-label="등록된 키 목록">
          <div className="card-header">
            <h3>등록된 키 목록</h3>
            <span className="muted">{keys.length}개</span>
          </div>
          {keys.length === 0 ? (
            <p className="muted">등록된 키가 없습니다. 오른쪽 패널에서 첫 키를 발급하세요.</p>
          ) : (
            <div className="table-scroll">
              <table className="data-table" data-testid="keys-table">
                <thead>
                  <tr>
                    <th>Key ID / 테넌트</th>
                    <th>허용 모델</th>
                    <th>한도 (RPM / TPM / Stream)</th>
                    <th>당일 토큰 / 예산</th>
                    <th>Inflight</th>
                    <th className="col-actions">동작</th>
                  </tr>
                </thead>
                <tbody>
                  {keys.map((k) => (
                    <tr key={k.key_id} className={editingKey === k.key_id ? "row-editing" : undefined}>
                      <td>
                        <code>{k.key_id}</code>
                        <div className="muted">{k.tenant_id}</div>
                      </td>
                      <td>{k.allowed_models.join(", ")}</td>
                      <td>
                        {editingKey === k.key_id ? (
                          <div className="inline-edit">
                            <input
                              aria-label="수정 RPM"
                              type="number"
                              value={editRpm}
                              onChange={(e) => setEditRpm(e.target.value)}
                            />
                            <input
                              aria-label="수정 예산"
                              type="number"
                              value={editBudget}
                              onChange={(e) => setEditBudget(e.target.value)}
                              placeholder="일 예산(비우면 해제)"
                            />
                          </div>
                        ) : (
                          `${k.rpm_limit} / ${k.tpm_limit.toLocaleString()} / ${k.max_concurrent_streams}`
                        )}
                      </td>
                      <td>
                        <div>{k.today_tokens.toLocaleString()}</div>
                        {k.budget_used_ratio != null ? (
                          <div className="budget-cell">
                            <div className="bar-track">
                              <div
                                className={`bar-fill${k.budget_used_ratio >= 0.9 ? " bar-fill-danger" : ""}`}
                                style={{ width: `${Math.min(100, Math.round(k.budget_used_ratio * 100))}%` }}
                              />
                            </div>
                            <span>{(k.budget_used_ratio * 100).toFixed(1)}%</span>
                          </div>
                        ) : (
                          <span className="muted">무제한</span>
                        )}
                      </td>
                      <td>{k.inflight}</td>
                      <td className="col-actions">
                        <div className="action-cell">
                          {editingKey === k.key_id ? (
                            <>
                              <button
                                type="button"
                                className="btn-primary"
                                onClick={() => void handleSavePatch(k.key_id)}
                              >
                                저장
                              </button>
                              <button type="button" className="btn-ghost" onClick={() => setEditingKey(null)}>
                                취소
                              </button>
                            </>
                          ) : (
                            <>
                              <button
                                type="button"
                                className="btn-secondary"
                                onClick={() => {
                                  setEditingKey(k.key_id);
                                  setEditRpm(String(k.rpm_limit));
                                  setEditBudget(k.daily_token_budget != null ? String(k.daily_token_budget) : "");
                                }}
                              >
                                수정
                              </button>
                              <button
                                type="button"
                                className="btn-secondary"
                                onClick={() => void handleRotate(k.key_id)}
                              >
                                재발급
                              </button>
                              <button
                                type="button"
                                className="btn-danger"
                                onClick={() => void handleDelete(k.key_id)}
                              >
                                폐기
                              </button>
                            </>
                          )}
                        </div>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </section>

        <section className="card editor-panel" aria-label="새 키 발급">
          <form onSubmit={handleCreate}>
            <h3>새 키 발급</h3>
            <fieldset className="fieldset">
              <legend>식별</legend>
              <label>
                키 ID (선택)
                <input
                  value={keyId}
                  onChange={(e) => setKeyId(e.target.value)}
                  placeholder="비우면 자동 생성"
                />
              </label>
              <label>
                테넌트 ID
                <input
                  value={tenantId}
                  onChange={(e) => setTenantId(e.target.value)}
                  placeholder="ten_alpha"
                  required
                />
              </label>
            </fieldset>
            <fieldset className="fieldset">
              <legend>권한</legend>
              <label>
                허용 모델 (쉼표 구분)
                <input
                  value={allowedModels}
                  onChange={(e) => setAllowedModels(e.target.value)}
                  required
                />
              </label>
              <label className="checkbox-label">
                <input
                  type="checkbox"
                  checked={semanticCache}
                  onChange={(e) => setSemanticCache(e.target.checked)}
                />
                시맨틱 캐시(L3) 허용
              </label>
            </fieldset>
            <fieldset className="fieldset fieldset-grid">
              <legend>한도</legend>
              <label>
                RPM 한도
                <input
                  type="number"
                  value={rpmLimit}
                  onChange={(e) => setRpmLimit(e.target.value)}
                  required
                />
              </label>
              <label>
                TPM 한도
                <input
                  type="number"
                  value={tpmLimit}
                  onChange={(e) => setTpmLimit(e.target.value)}
                  required
                />
              </label>
              <label>
                최대 동시 스트림
                <input
                  type="number"
                  value={maxStreams}
                  onChange={(e) => setMaxStreams(e.target.value)}
                  required
                />
              </label>
              <label>
                일 토큰 예산 (선택)
                <input
                  type="number"
                  value={dailyBudget}
                  onChange={(e) => setDailyBudget(e.target.value)}
                  placeholder="무제한"
                />
              </label>
            </fieldset>
            <div className="editor-footer">
              <span className="muted">토큰은 발급 직후 1회만 표시됩니다.</span>
              <button type="submit" className="btn-primary">
                키 발급
              </button>
            </div>
          </form>
        </section>
      </div>
    </section>
  );
}

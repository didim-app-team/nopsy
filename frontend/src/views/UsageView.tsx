import { useEffect, useState, type FormEvent } from "react";
import { adminApi, type Schemas } from "../api/client";
import { ErrorBanner } from "../components/ErrorBanner";
import { PageHeader } from "../components/PageHeader";

function formatYyyymmdd(d: Date): string {
  const y = d.getUTCFullYear();
  const m = String(d.getUTCMonth() + 1).padStart(2, "0");
  const day = String(d.getUTCDate()).padStart(2, "0");
  return `${y}${m}${day}`;
}

export function UsageView() {
  const today = new Date();
  const weekAgo = new Date(today.getTime() - 6 * 86_400_000);
  const [from, setFrom] = useState(formatYyyymmdd(weekAgo));
  const [to, setTo] = useState(formatYyyymmdd(today));
  const [tenantId, setTenantId] = useState("");
  const [keyId, setKeyId] = useState("");
  const [model, setModel] = useState("");
  const [groupBy, setGroupBy] = useState<Schemas["UsageGroupBy"]>("day");
  const [data, setData] = useState<Schemas["UsageResponse"] | null>(null);
  const [error, setError] = useState<unknown>(null);

  const load = async () => {
    setError(null);
    try {
      const res = await adminApi.getUsage({
        from,
        to,
        tenant_id: tenantId || undefined,
        key_id: keyId || undefined,
        model: model || undefined,
        group_by: groupBy,
      });
      setData(res);
    } catch (err) {
      setError(err);
    }
  };

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const onSubmit = (e: FormEvent) => {
    e.preventDefault();
    void load();
  };

  const maxTokens = Math.max(1, ...(data?.buckets.map((b) => b.total_tokens) ?? [1]));

  return (
    <section className="view-section">
      <PageHeader
        title="사용량 집계 (최대 35일)"
        description="테넌트·키·모델별 요청·토큰·캐시 적중 집계 (UTC 일 단위)"
        meta={data ? `${data.from} ~ ${data.to}` : undefined}
      />
      <ErrorBanner error={error} onDismiss={() => setError(null)} />

      <section className="card" aria-label="조회 조건">
        <form className="form-grid" onSubmit={onSubmit}>
          <label>
            시작일 (YYYYMMDD)
            <input value={from} onChange={(e) => setFrom(e.target.value)} required />
          </label>
          <label>
            종료일 (YYYYMMDD)
            <input value={to} onChange={(e) => setTo(e.target.value)} required />
          </label>
          <label>
            테넌트 ID
            <input value={tenantId} onChange={(e) => setTenantId(e.target.value)} placeholder="전체" />
          </label>
          <label>
            키 ID
            <input value={keyId} onChange={(e) => setKeyId(e.target.value)} placeholder="전체" />
          </label>
          <label>
            모델
            <input value={model} onChange={(e) => setModel(e.target.value)} placeholder="전체" />
          </label>
          <label>
            집계 기준
            <select
              value={groupBy}
              onChange={(e) => setGroupBy(e.target.value as Schemas["UsageGroupBy"])}
            >
              <option value="day">일별 (day)</option>
              <option value="key">키별 (key)</option>
              <option value="model">모델별 (model)</option>
            </select>
          </label>
          <div className="form-actions">
            <button type="submit" className="btn-primary">
              사용량 조회
            </button>
          </div>
        </form>
      </section>

      {data && (
        <>
          <div className="kpi-grid">
            <div className="card kpi-card">
              <span className="kpi-label">총 요청 수</span>
              <strong className="kpi-value">{data.totals.requests.toLocaleString()}</strong>
            </div>
            <div className="card kpi-card">
              <span className="kpi-label">총 토큰 (Prompt + Completion)</span>
              <strong className="kpi-value">{data.totals.total_tokens.toLocaleString()}</strong>
              <span className="muted">
                입력 {data.totals.prompt_tokens.toLocaleString()} / 출력{" "}
                {data.totals.completion_tokens.toLocaleString()}
              </span>
            </div>
            <div className="card kpi-card">
              <span className="kpi-label">캐시 적중 수</span>
              <strong className="kpi-value">{data.totals.cache_hits.toLocaleString()}</strong>
            </div>
            <div className="card kpi-card">
              <span className="kpi-label">캐시 적중률</span>
              <strong className="kpi-value">
                {data.totals.requests > 0
                  ? `${((data.totals.cache_hits / data.totals.requests) * 100).toFixed(1)}%`
                  : "—"}
              </strong>
            </div>
          </div>

          <div className="card">
            <div className="card-header">
              <h3>버킷별 토큰 비중 및 상세 표</h3>
              <span className="muted">{data.buckets.length}개 버킷</span>
            </div>
            {data.buckets.length === 0 ? (
              <p className="muted">조회 조건에 해당하는 사용량이 없습니다.</p>
            ) : (
              <table className="data-table">
                <thead>
                  <tr>
                    <th>버킷 ({data.group_by})</th>
                    <th>요청</th>
                    <th>총 토큰</th>
                    <th>캐시 적중</th>
                    <th>비중</th>
                  </tr>
                </thead>
                <tbody>
                  {data.buckets.map((b) => (
                    <tr key={b.group}>
                      <td>{b.group}</td>
                      <td>{b.requests.toLocaleString()}</td>
                      <td>{b.total_tokens.toLocaleString()}</td>
                      <td>{b.cache_hits.toLocaleString()}</td>
                      <td>
                        <div className="bar-track">
                          <div
                            className="bar-fill"
                            style={{ width: `${Math.round((b.total_tokens / maxTokens) * 100)}%` }}
                          />
                        </div>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        </>
      )}
    </section>
  );
}

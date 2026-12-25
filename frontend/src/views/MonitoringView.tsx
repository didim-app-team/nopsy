import { useState } from "react";
import { adminApi, type Schemas } from "../api/client";
import { PageHeader } from "../components/PageHeader";
import { TimeSeriesChart } from "../components/TimeSeriesChart";

export function MonitoringView({
  gatewaySeries,
  npuSeries,
  placementSeries,
  endpoints,
  circuitEvents,
}: {
  gatewaySeries: readonly Schemas["GatewaySampleView"][];
  npuSeries: readonly Schemas["NpuSamplePoint"][];
  placementSeries: readonly Schemas["PlacementSamplePoint"][];
  endpoints: readonly Schemas["EndpointSnapshotSchema"][];
  circuitEvents: readonly Schemas["SequencedCircuitEvent"][];
}) {
  const [groupBy, setGroupBy] = useState<Schemas["GatewayGroupKey"]>("model");
  const [groupSample, setGroupSample] = useState<Schemas["GatewaySampleView"] | null>(null);

  const latestGw = gatewaySeries[gatewaySeries.length - 1];
  const latestNpu = npuSeries[npuSeries.length - 1];
  const latestPl = placementSeries[placementSeries.length - 1];
  const hasPartial = Boolean(latestGw?.partial || latestNpu?.partial || latestPl?.partial);

  const loadGroupBreakdown = async (nextGroup: Schemas["GatewayGroupKey"]) => {
    setGroupBy(nextGroup);
    try {
      const resp = await adminApi.getGatewayMonitoring({ group_by: nextGroup });
      setGroupSample(resp.series[resp.series.length - 1] ?? null);
    } catch {
      // keep existing view
    }
  };

  const activeGroups = (groupSample ?? latestGw)?.groups ?? {};

  return (
    <section className="view-section">
      <PageHeader
        title="실시간 모니터링 (최근 30분)"
        description="5초 주기 스크레이프 시계열과 서킷 이벤트(SSE)"
        meta={
          latestGw
            ? `마지막 수집 ${new Date(latestGw.scraped_at_unix_ms).toLocaleTimeString()}`
            : "수집 대기 중"
        }
      />

      {hasPartial && (
        <div role="alert" className="banner banner-warn">
          일부 스크레이프 대상 응답이 누락되어 부분 합산(partial: true) 상태입니다.
        </div>
      )}

      <h3 className="section-title">게이트웨이 트래픽</h3>
      <div className="two-col">
        <TimeSeriesChart
          title="게이트웨이 RPS"
          unit="req/s"
          testId="gateway-rps-chart"
          points={gatewaySeries.map((s) => ({ ts: s.scraped_at_unix_ms, value: s.rps }))}
          circuitEvents={circuitEvents}
        />
        <TimeSeriesChart
          title="게이트웨이 캐시 적중률"
          unit="%"
          color="#34d399"
          points={gatewaySeries.map((s) => ({
            ts: s.scraped_at_unix_ms,
            value: s.cache_hit_ratio * 100,
          }))}
          circuitEvents={circuitEvents}
        />
        <TimeSeriesChart
          title="요청 지연 p95"
          unit="ms"
          color="#f59e0b"
          points={gatewaySeries.map((s) => ({
            ts: s.scraped_at_unix_ms,
            value: s.duration_p95_ms ?? 0,
          }))}
          circuitEvents={circuitEvents}
        />
        <TimeSeriesChart
          title="쿼터 거절 / 폴백 RPS"
          unit="req/s"
          color="#f87171"
          points={gatewaySeries.map((s) => ({
            ts: s.scraped_at_unix_ms,
            value: s.quota_rejection_rps + s.fallback_rps,
          }))}
          circuitEvents={circuitEvents}
        />
      </div>

      <div className="card">
        <div className="card-header">
          <h3>게이트웨이 차원별 집계</h3>
          <div className="segmented" role="group" aria-label="집계 차원">
            {(["model", "tenant_id", "task"] as const).map((g) => (
              <button
                key={g}
                type="button"
                aria-pressed={groupBy === g}
                className={groupBy === g ? "segmented-btn segmented-btn-active" : "segmented-btn"}
                onClick={() => void loadGroupBreakdown(g)}
              >
                {g}
              </button>
            ))}
          </div>
        </div>
        {Object.keys(activeGroups).length === 0 ? (
          <p className="muted">현재 선택된 차원에 집계된 구간 지표가 없습니다.</p>
        ) : (
          <table className="data-table">
            <thead>
              <tr>
                <th>구분</th>
                <th>RPS</th>
                <th>tok/s</th>
                <th>에러율</th>
                <th>캐시 적중률</th>
                <th>p95 (ms)</th>
              </tr>
            </thead>
            <tbody>
              {Object.entries(activeGroups).map(([name, m]) => (
                <tr key={name}>
                  <td>{name}</td>
                  <td>{m.rps.toFixed(2)}</td>
                  <td>{m.tokens_per_sec.toFixed(1)}</td>
                  <td>{(m.error_ratio * 100).toFixed(1)}%</td>
                  <td>{(m.cache_hit_ratio * 100).toFixed(1)}%</td>
                  <td>{m.duration_p95_ms != null ? m.duration_p95_ms.toFixed(0) : "—"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>

      <h3 className="section-title">NPU 및 배치</h3>
      <div className="card">
        <div className="card-header">
          <h3>엔드포인트 상태</h3>
          <span className="muted">{endpoints.length}개</span>
        </div>
        <table className="data-table" data-testid="npu-endpoints-table">
          <thead>
            <tr>
              <th>엔드포인트</th>
              <th>모델</th>
              <th>제품 / 역할</th>
              <th>라우팅 상태</th>
              <th>대기열 / KV 캐시</th>
            </tr>
          </thead>
          <tbody>
            {endpoints.map((ep) => (
              <tr key={ep.endpoint_id}>
                <td>{ep.endpoint_id}</td>
                <td>{ep.model_name}</td>
                <td>
                  {ep.npu_product} ({ep.serving_role})
                </td>
                <td>
                  <span
                    className={`badge ${
                      ep.routing_state === "HEALTHY"
                        ? "badge-ok"
                        : ep.routing_state === "DEGRADED"
                          ? "badge-warn"
                          : "badge-danger"
                    }`}
                  >
                    {ep.routing_state}
                  </span>
                </td>
                <td>
                  대기 {ep.vllm_queue_waiting} / KV {ep.vllm_kv_cache_usage_pct.toFixed(1)}%
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      {latestNpu && latestNpu.devices.length > 0 && (
        <div className="card">
          <div className="card-header">
            <h3>NPU 칩</h3>
            <span className="muted">{latestNpu.devices.length}개</span>
          </div>
          <table className="data-table">
            <thead>
              <tr>
                <th>칩 (UUID)</th>
                <th>모델</th>
                <th>사용률</th>
                <th>온도</th>
                <th>전력</th>
                <th>메모리</th>
              </tr>
            </thead>
            <tbody>
              {latestNpu.devices.map((d) => (
                <tr key={`${d.endpoint_id}-${d.uuid}`}>
                  <td>
                    {d.device} ({d.uuid})
                  </td>
                  <td>{d.model}</td>
                  <td>{d.utilization.toFixed(1)}%</td>
                  <td>{d.temperature_c.toFixed(1)} °C</td>
                  <td>{d.power_w.toFixed(1)} W</td>
                  <td>
                    {(d.memory_used_bytes / 1024 ** 3).toFixed(1)} /{" "}
                    {(d.memory_total_bytes / 1024 ** 3).toFixed(1)} GiB
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      <div className="two-col">
        <div className="card">
          <h3>배치(Placement) 현황</h3>
          {!latestPl ? (
            <p className="muted">배치 메트릭 없음</p>
          ) : (
            <>
              <p className="muted">
                제품별 빈 카드:{" "}
                {latestPl.products
                  .map(
                    (p) =>
                      `${p.product}: 빈 카드 ${p.whole_free_cards}장 (고립 칩 ${p.stranded_devices})`,
                  )
                  .join(", ") || "—"}
              </p>
              <table className="data-table">
                <thead>
                  <tr>
                    <th>모델</th>
                    <th>그룹 / 레플리카</th>
                    <th>판정</th>
                    <th>KV% / TTFT p95</th>
                  </tr>
                </thead>
                <tbody>
                  {latestPl.models.map((m) => (
                    <tr key={`${m.namespace}/${m.model}`}>
                      <td>{m.model}</td>
                      <td>
                        {m.group_size}칩 × {m.replicas}
                      </td>
                      <td>{m.verdict}</td>
                      <td>
                        {m.kv_cache_usage_percent.toFixed(1)}% / {m.ttft_p95_ms.toFixed(0)} ms
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </>
          )}
        </div>

        <div className="card" data-testid="circuit-live-feed">
          <div className="card-header">
            <h3>실시간 서킷 이벤트 피드 (SSE)</h3>
            <span className="muted">{circuitEvents.length}건</span>
          </div>
          {circuitEvents.length === 0 ? (
            <p className="muted">수신된 서킷 이벤트 없음</p>
          ) : (
            <ul className="event-feed event-feed-scroll">
              {[...circuitEvents].reverse().map((ev) => (
                <li key={ev.seq}>
                  <code>#{ev.seq}</code> <strong>{ev.endpoint_id}</strong> —{" "}
                  <span className="badge badge-danger">{ev.reason}</span>{" "}
                  <span className="muted">({new Date(ev.at_unix_ms).toLocaleTimeString()})</span>
                </li>
              ))}
            </ul>
          )}
        </div>
      </div>
    </section>
  );
}

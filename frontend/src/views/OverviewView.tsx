import type { Schemas } from "../api/client";
import { PageHeader } from "../components/PageHeader";
import { TimeSeriesChart } from "../components/TimeSeriesChart";

export function OverviewView({
  gatewaySeries,
  endpoints,
  circuitEvents,
}: {
  gatewaySeries: readonly Schemas["GatewaySampleView"][];
  endpoints: readonly Schemas["EndpointSnapshotSchema"][];
  circuitEvents: readonly Schemas["SequencedCircuitEvent"][];
}) {
  const latest = gatewaySeries[gatewaySeries.length - 1];
  const errRatio = latest
    ? (latest.status_ratios["4xx"] ?? 0) + (latest.status_ratios["5xx"] ?? 0)
    : 0;
  const openEndpoints = endpoints.filter((e) => e.routing_state === "CIRCUIT_OPEN").length;
  const degradedEndpoints = endpoints.filter((e) => e.routing_state === "DEGRADED").length;
  const healthyEndpoints = endpoints.filter((e) => e.routing_state === "HEALTHY").length;

  return (
    <section className="view-section">
      <PageHeader
        title="클러스터 개요"
        description="게이트웨이 트래픽·지연·캐시와 NPU 엔드포인트 상태 요약"
        meta={
          latest
            ? `마지막 수집 ${new Date(latest.scraped_at_unix_ms).toLocaleTimeString()} · 5초 주기`
            : "수집 대기 중"
        }
      />
      <div className="kpi-grid">
        <div className="card kpi-card">
          <span className="kpi-label">초당 요청 (RPS)</span>
          <strong className="kpi-value" data-testid="overview-rps">
            {(latest?.rps ?? 0).toFixed(2)}
          </strong>
          <span className="muted">활성 스트림: {latest?.inflight_streams ?? 0}</span>
        </div>
        <div className="card kpi-card">
          <span className="kpi-label">에러 비율 (4xx+5xx)</span>
          <strong className="kpi-value">{(errRatio * 100).toFixed(1)}%</strong>
          <span className="muted">폴백 비율: {((latest?.fallback_ratio ?? 0) * 100).toFixed(1)}%</span>
        </div>
        <div className="card kpi-card">
          <span className="kpi-label">p95 지연 / TTFT p95</span>
          <strong className="kpi-value">
            {latest?.duration_p95_ms != null ? `${latest.duration_p95_ms.toFixed(0)} ms` : "—"}
          </strong>
          <span className="muted">
            TTFT p95: {latest?.ttft_p95_ms != null ? `${latest.ttft_p95_ms.toFixed(0)} ms` : "—"}
          </span>
        </div>
        <div className="card kpi-card">
          <span className="kpi-label">캐시 적중률</span>
          <strong className="kpi-value">{((latest?.cache_hit_ratio ?? 0) * 100).toFixed(1)}%</strong>
          <span className="muted">토큰 처리율: {(latest?.tokens_per_sec ?? 0).toFixed(1)} tok/s</span>
        </div>
        <div className={`card kpi-card${openEndpoints > 0 ? " kpi-card-alert" : ""}`}>
          <span className="kpi-label">NPU 엔드포인트 / 서킷</span>
          <strong className="kpi-value kpi-value-sm" data-testid="overview-circuit-summary">
            정상 {healthyEndpoints} / 주의 {degradedEndpoints} / 차단 {openEndpoints}
          </strong>
          <span className="muted">최근 30분 서킷 이벤트: {circuitEvents.length}건</span>
        </div>
      </div>

      <div className="two-col">
        <TimeSeriesChart
          title="최근 30분 초당 요청 추이 (RPS)"
          unit="req/s"
          testId="overview-rps-chart"
          points={gatewaySeries.map((s) => ({ ts: s.scraped_at_unix_ms, value: s.rps }))}
          circuitEvents={circuitEvents}
        />
        <TimeSeriesChart
          title="최근 30분 p95 요청 지연 추이"
          unit="ms"
          color="#a78bfa"
          points={gatewaySeries.map((s) => ({
            ts: s.scraped_at_unix_ms,
            value: s.duration_p95_ms ?? 0,
          }))}
          circuitEvents={circuitEvents}
        />
      </div>

      <div className="card">
        <div className="card-header">
          <h3>최근 서킷 개방(CIRCUIT_OPEN) 이벤트</h3>
          <span className="muted">최신 8건</span>
        </div>
        {circuitEvents.length === 0 ? (
          <p className="muted">최근 30분 내 서킷 이벤트가 없습니다.</p>
        ) : (
          <table className="data-table">
            <thead>
              <tr>
                <th>Seq</th>
                <th>엔드포인트</th>
                <th>사유</th>
                <th>시각</th>
              </tr>
            </thead>
            <tbody>
              {[...circuitEvents]
                .reverse()
                .slice(0, 8)
                .map((ev) => (
                  <tr key={ev.seq}>
                    <td>#{ev.seq}</td>
                    <td>{ev.endpoint_id}</td>
                    <td>
                      <span className="badge badge-danger">{ev.reason}</span>
                    </td>
                    <td>{new Date(ev.at_unix_ms).toLocaleString()}</td>
                  </tr>
                ))}
            </tbody>
          </table>
        )}
      </div>
    </section>
  );
}

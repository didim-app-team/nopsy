import type { Schemas } from "../api/client";

export interface ChartPoint {
  ts: number;
  value: number;
}

export function TimeSeriesChart({
  title,
  unit,
  points,
  circuitEvents = [],
  color = "#38bdf8",
  testId,
}: {
  title: string;
  unit: string;
  points: readonly ChartPoint[];
  circuitEvents?: readonly Schemas["SequencedCircuitEvent"][];
  color?: string;
  testId?: string;
}) {
  const width = 560;
  const height = 140;
  const padX = 24;
  const padY = 18;

  const latest = points.length > 0 ? points[points.length - 1].value : 0;
  const minTs = points.length > 0 ? points[0].ts : 0;
  const maxTs = points.length > 1 ? points[points.length - 1].ts : minTs + 1;
  const maxVal = Math.max(1, ...points.map((p) => p.value));

  const toX = (ts: number) => {
    if (points.length <= 1 || maxTs <= minTs) {
      return width / 2;
    }
    return padX + ((ts - minTs) / (maxTs - minTs)) * (width - padX * 2);
  };
  const toY = (val: number) =>
    height - padY - (Math.max(0, val) / maxVal) * (height - padY * 2);

  const pathD = points
    .map((p, i) => `${i === 0 ? "M" : "L"} ${toX(p.ts).toFixed(1)} ${toY(p.value).toFixed(1)}`)
    .join(" ");

  const markers =
    points.length > 0
      ? circuitEvents.filter((ev) => ev.at_unix_ms >= minTs - 5_000 && ev.at_unix_ms <= maxTs + 60_000)
      : [];

  return (
    <div className="card chart-card" data-testid={testId}>
      <div className="chart-header">
        <span>{title}</span>
        <strong>
          {latest.toFixed(2)} {unit}
        </strong>
      </div>
      {points.length === 0 ? (
        <p className="muted">스크레이프 샘플 수집 대기 중…</p>
      ) : (
        <svg viewBox={`0 0 ${width} ${height}`} className="chart-svg" aria-label={title}>
          <line x1={padX} y1={height - padY} x2={width - padX} y2={height - padY} stroke="#334155" />
          <path d={pathD} fill="none" stroke={color} strokeWidth="2.2" />
          {points.map((p) => (
            <circle key={p.ts} cx={toX(p.ts)} cy={toY(p.value)} r="2.6" fill={color} />
          ))}
          {markers.map((ev) => {
            const x = Math.min(width - padX, Math.max(padX, toX(ev.at_unix_ms)));
            return (
              <g key={ev.seq} data-testid={`circuit-marker-${ev.seq}`}>
                <line
                  x1={x}
                  y1={padY / 2}
                  x2={x}
                  y2={height - padY}
                  stroke="#ef4444"
                  strokeDasharray="3 3"
                  strokeWidth="1.5"
                />
                <circle cx={x} cy={padY} r="4" fill="#ef4444" />
              </g>
            );
          })}
        </svg>
      )}
    </div>
  );
}

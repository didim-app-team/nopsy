export interface TimedPoint {
  scraped_at_unix_ms: number;
}

export function mergeTimeSeries<T extends TimedPoint>(
  existing: readonly T[],
  incoming: readonly T[],
  retentionSecs: number,
  maxPoints: number,
  nowMs?: number,
): T[] {
  const byTs = new Map<number, T>();
  for (const p of existing) {
    byTs.set(p.scraped_at_unix_ms, p);
  }
  for (const p of incoming) {
    byTs.set(p.scraped_at_unix_ms, p);
  }
  const sorted = Array.from(byTs.values()).sort(
    (a, b) => a.scraped_at_unix_ms - b.scraped_at_unix_ms,
  );
  if (sorted.length === 0) {
    return [];
  }
  const refNow = nowMs ?? sorted[sorted.length - 1].scraped_at_unix_ms;
  const minTs = refNow - retentionSecs * 1000;
  const withinRetention = sorted.filter((p) => p.scraped_at_unix_ms >= minTs);
  if (withinRetention.length <= maxPoints) {
    return withinRetention;
  }
  return withinRetention.slice(withinRetention.length - maxPoints);
}

export function latestSampleMs<T extends TimedPoint>(series: readonly T[]): number | undefined {
  if (series.length === 0) {
    return undefined;
  }
  return series[series.length - 1].scraped_at_unix_ms;
}

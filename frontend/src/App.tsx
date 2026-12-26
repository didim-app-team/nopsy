import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import {
  ApiClientError,
  adminApi,
  getStoredToken,
  setStoredToken,
  subscribeCircuitStream,
  type Schemas,
} from "./api/client";
import { ErrorBanner } from "./components/ErrorBanner";
import { latestSampleMs, mergeTimeSeries } from "./state/timeseries";
import { KeysView } from "./views/KeysView";
import { ModelsView } from "./views/ModelsView";
import { MonitoringView } from "./views/MonitoringView";
import { OpsView } from "./views/OpsView";
import { ProfileView } from "./views/ProfileView";
import { OverviewView } from "./views/OverviewView";
import { UsageView } from "./views/UsageView";
import { VirtualModelsView } from "./views/VirtualModelsView";
import "./styles.css";

type TabId =
  | "overview"
  | "monitoring"
  | "usage"
  | "keys"
  | "virtual-models"
  | "models"
  | "profile"
  | "ops";

const TABS: { id: TabId; label: string }[] = [
  { id: "overview", label: "개요" },
  { id: "monitoring", label: "모니터링" },
  { id: "usage", label: "사용량" },
  { id: "keys", label: "키" },
  { id: "virtual-models", label: "가상 모델" },
  { id: "models", label: "모델" },
  { id: "profile", label: "Profile" },
  { id: "ops", label: "운영 설정" },
];

export function App() {
  const [authed, setAuthed] = useState<boolean>(() => Boolean(getStoredToken()));
  const [tokenInput, setTokenInput] = useState("");
  const [authError, setAuthError] = useState<unknown>(null);
  const [tab, setTab] = useState<TabId>("overview");

  const [gatewaySeries, setGatewaySeries] = useState<Schemas["GatewaySampleView"][]>([]);
  const [npuSeries, setNpuSeries] = useState<Schemas["NpuSamplePoint"][]>([]);
  const [placementSeries, setPlacementSeries] = useState<Schemas["PlacementSamplePoint"][]>([]);
  const [endpoints, setEndpoints] = useState<Schemas["EndpointSnapshotSchema"][]>([]);
  const [circuitEvents, setCircuitEvents] = useState<Schemas["SequencedCircuitEvent"][]>([]);

  const gwCursorRef = useRef<number | undefined>(undefined);
  const npuCursorRef = useRef<number | undefined>(undefined);
  const plCursorRef = useRef<number | undefined>(undefined);

  const handleLogout = useCallback(() => {
    setStoredToken(null);
    setAuthed(false);
    setGatewaySeries([]);
    setNpuSeries([]);
    setPlacementSeries([]);
    setEndpoints([]);
    setCircuitEvents([]);
    gwCursorRef.current = undefined;
    npuCursorRef.current = undefined;
    plCursorRef.current = undefined;
  }, []);

  const pollTelemetry = useCallback(async () => {
    try {
      const [gw, npu, pl, ep] = await Promise.all([
        adminApi.getGatewayMonitoring({ since_unix_ms: gwCursorRef.current }),
        adminApi.getNpuMonitoring(npuCursorRef.current),
        adminApi.getPlacementMonitoring(plCursorRef.current),
        adminApi.listEndpoints(),
      ]);

      setGatewaySeries((prev) => {
        const maxPts = Math.max(1, Math.floor(gw.retention_secs / Math.max(1, gw.scrape_interval_secs)));
        const merged = mergeTimeSeries(prev, gw.series, gw.retention_secs, maxPts);
        gwCursorRef.current = latestSampleMs(merged);
        return merged;
      });
      setNpuSeries((prev) => {
        const maxPts = Math.max(1, Math.floor(npu.retention_secs / Math.max(1, npu.scrape_interval_secs)));
        const merged = mergeTimeSeries(prev, npu.series, npu.retention_secs, maxPts);
        npuCursorRef.current = latestSampleMs(merged);
        return merged;
      });
      setPlacementSeries((prev) => {
        const maxPts = Math.max(1, Math.floor(pl.retention_secs / Math.max(1, pl.scrape_interval_secs)));
        const merged = mergeTimeSeries(prev, pl.series, pl.retention_secs, maxPts);
        plCursorRef.current = latestSampleMs(merged);
        return merged;
      });
      setEndpoints(ep.endpoints);
    } catch (err) {
      if (err instanceof ApiClientError && err.status === 401) {
        handleLogout();
      }
    }
  }, [handleLogout]);

  useEffect(() => {
    if (!authed) {
      return;
    }
    void pollTelemetry();
    const timer = window.setInterval(() => {
      void pollTelemetry();
    }, 5_000);

    const stream = subscribeCircuitStream(
      (ev) => {
        setCircuitEvents((prev) => {
          if (prev.some((x) => x.seq === ev.seq)) {
            return prev;
          }
          const next = [...prev, ev].sort((a, b) => a.seq - b.seq);
          return next.slice(Math.max(0, next.length - 500));
        });
        // 서킷 이벤트가 도착하면 엔드포인트 라우팅 상태도 즉시 갱신한다.
        void adminApi
          .listEndpoints()
          .then((res) => setEndpoints(res.endpoints))
          .catch(() => {});
      },
      { onUnauthorized: handleLogout },
    );

    return () => {
      window.clearInterval(timer);
      stream.close();
    };
  }, [authed, pollTelemetry, handleLogout]);

  const handleLogin = async (e: FormEvent) => {
    e.preventDefault();
    setAuthError(null);
    const trimmed = tokenInput.trim();
    if (!trimmed) {
      return;
    }
    try {
      await adminApi.verifyToken(trimmed);
      setStoredToken(trimmed);
      setTokenInput("");
      setAuthed(true);
    } catch (err) {
      setAuthError(err);
    }
  };

  if (!authed) {
    return (
      <main className="login-shell">
        <form className="card login-card" onSubmit={handleLogin}>
          <h1>Nopsy Admin Console</h1>
          <p className="muted">
            ClusterIP 전용 관리 콘솔입니다. 토큰은 현재 브라우저 탭의 sessionStorage에만 보관됩니다.
          </p>
          <ErrorBanner error={authError} onDismiss={() => setAuthError(null)} />
          <label>
            관리자 토큰
            <input
              type="password"
              placeholder="관리자 Bearer 토큰 입력"
              value={tokenInput}
              onChange={(e) => setTokenInput(e.target.value)}
              required
            />
          </label>
          <button type="submit" className="btn-primary" style={{ marginTop: "0.75rem" }}>
            접속
          </button>
        </form>
      </main>
    );
  }

  return (
    <div className="app-shell">
      <header className="topbar">
        <div className="brand">
          <strong>Nopsy</strong> <span className="muted">Admin Console</span>
        </div>
        <nav className="topnav" aria-label="주 메뉴">
          {TABS.map((t) => (
            <button
              key={t.id}
              type="button"
              className={tab === t.id ? "nav-btn nav-btn-active" : "nav-btn"}
              onClick={() => setTab(t.id)}
            >
              {t.label}
            </button>
          ))}
        </nav>
        <button type="button" className="btn-ghost" onClick={handleLogout}>
          로그아웃
        </button>
      </header>

      <main className="content">
        {tab === "overview" && (
          <OverviewView
            gatewaySeries={gatewaySeries}
            endpoints={endpoints}
            circuitEvents={circuitEvents}
          />
        )}
        {tab === "monitoring" && (
          <MonitoringView
            gatewaySeries={gatewaySeries}
            npuSeries={npuSeries}
            placementSeries={placementSeries}
            endpoints={endpoints}
            circuitEvents={circuitEvents}
          />
        )}
        {tab === "usage" && <UsageView />}
        {tab === "keys" && <KeysView />}
        {tab === "virtual-models" && <VirtualModelsView />}
        {tab === "models" && <ModelsView />}
        {tab === "profile" && <ProfileView />}
        {tab === "ops" && <OpsView />}
      </main>
    </div>
  );
}

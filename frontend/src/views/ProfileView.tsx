import { useEffect, useMemo, useState } from "react";
import { adminApi, getStoredToken, type Schemas } from "../api/client";
import { ErrorBanner } from "../components/ErrorBanner";
import { PageHeader } from "../components/PageHeader";

type Model = Schemas["NopsyModelItem"];
type Profile = Schemas["ProfileView"];

function defaultRequest(model: Model | undefined): string {
  const name = model?.spec.servedModelName ?? "model";
  switch (model?.spec.task) {
    case "embedding":
      return JSON.stringify({ model: name, input: "프로파일 측정 문장" }, null, 2);
    case "rerank":
      return JSON.stringify({ model: name, query: "프로파일", documents: ["문서 하나", "문서 둘"] }, null, 2);
    case "audio_transcription":
      return JSON.stringify({ model: name, prompt: "프로파일 측정" }, null, 2);
    default:
      return JSON.stringify(
        {
          model: name,
          messages: [{ role: "user", content: "서울의 날씨는" }],
          max_tokens: 16,
          temperature: 0,
        },
        null,
        2,
      );
  }
}

function replicaCount(model: Model | undefined, role: string): number {
  if (!model) return 0;
  const disagg = model.spec.disaggregation as
    | { prefill?: { replicas?: number }; decode?: { replicas?: number } }
    | null
    | undefined;
  if (role === "prefill") return disagg?.prefill?.replicas ?? 0;
  if (role === "decode") return disagg?.decode?.replicas ?? 0;
  return model.spec.replicas ?? 0;
}

export function ProfileView() {
  const [models, setModels] = useState<Model[]>([]);
  const [modelName, setModelName] = useState("");
  const [role, setRole] = useState("agg");
  const [confirm, setConfirm] = useState("");
  const [session, setSession] = useState<Profile | null>(null);
  const [requestText, setRequestText] = useState(defaultRequest(undefined));
  const [responseText, setResponseText] = useState("");
  const [files, setFiles] = useState<string[]>([]);
  const [warmed, setWarmed] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [busy, setBusy] = useState(false);

  const selected = models.find((m) => m.name === modelName);
  const disagg = Boolean(selected?.spec.disaggregation);
  const needsConfirm = replicaCount(selected, disagg ? role : "agg") <= 1;
  const canStart = Boolean(modelName) && (!needsConfirm || confirm === modelName);

  const roles = useMemo(() => (disagg ? ["prefill", "decode"] : ["agg"]), [disagg]);

  useEffect(() => {
    adminApi
      .listModels()
      .then((res) => {
        setModels(res.models);
        if (!modelName && res.models[0]) setModelName(res.models[0].name);
      })
      .catch(setError);
    adminApi
      .listProfiles()
      .then((res) => setSession(res.profiles[0] ?? null))
      .catch(() => undefined);
  }, [modelName]);

  useEffect(() => {
    if (!session || session.phase === "Ready" || session.phase === "Failed") return;
    const id = window.setInterval(() => {
      refresh().catch(setError);
    }, 2000);
    return () => window.clearInterval(id);
  }, [session]);

  useEffect(() => {
    if (disagg && role === "agg") setRole("prefill");
    if (!disagg) setRole("agg");
    setRequestText(defaultRequest(selected));
  }, [disagg, role, selected]);

  async function refresh() {
    const res = await adminApi.listProfiles();
    const current = res.profiles[0] ?? null;
    setSession(current);
    setWarmed(Boolean(current?.warmup_done));
    if (current?.captured) {
      const listed = await adminApi.listProfileFiles(current.name);
      setFiles(listed.files);
    }
  }

  async function start() {
    setBusy(true);
    setError(null);
    try {
      await adminApi.createProfile({
        model: modelName,
        role: disagg ? role : "agg",
        confirm: needsConfirm ? confirm : undefined,
      });
      await refresh();
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  }

  async function warmup() {
    if (!session) return;
    setBusy(true);
    setError(null);
    try {
      await adminApi.warmupProfile(session.name);
      setWarmed(true);
      await refresh();
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  }

  async function capture() {
    if (!session) return;
    setBusy(true);
    setError(null);
    try {
      const body = JSON.parse(requestText) as Record<string, unknown>;
      const res = await adminApi.captureProfile(session.name, { request: body });
      setResponseText(JSON.stringify(res.response, null, 2));
      await refresh();
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  }

  async function download(file: string) {
    if (!session) return;
    const token = getStoredToken();
    const resp = await fetch(
      `/api/admin/v1/profiles/${encodeURIComponent(session.name)}/files/${file
        .split("/")
        .map(encodeURIComponent)
        .join("/")}`,
      { headers: token ? { authorization: `Bearer ${token}` } : {} },
    );
    if (!resp.ok) {
      setError(new Error(`download failed: ${resp.status}`));
      return;
    }
    const blob = await resp.blob();
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = file;
    a.click();
    URL.revokeObjectURL(url);
  }

  async function stop() {
    if (!session) return;
    setBusy(true);
    setError(null);
    try {
      await adminApi.deleteProfile(session.name);
      setSession(null);
      setFiles([]);
      setWarmed(false);
      setResponseText("");
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  }

  const ready = session?.phase === "Ready";

  return (
    <section>
      <PageHeader title="Profile" description="격리된 세션에서 RBLN 트레이스를 녹화하고 .pb 파일을 받습니다." />
      <ErrorBanner error={error} onDismiss={() => setError(null)} />
      <label>
        모델
        <select value={modelName} onChange={(e) => setModelName(e.target.value)}>
          {models.map((m) => (
            <option key={m.name} value={m.name}>
              {m.name}
            </option>
          ))}
        </select>
      </label>
      <label>
        역할
        <select value={role} onChange={(e) => setRole(e.target.value)}>
          {roles.map((r) => (
            <option key={r} value={r}>
              {r}
            </option>
          ))}
        </select>
      </label>
      {needsConfirm && (
        <label>
          서빙 중단 확인
          <input
            aria-label="모델명 확인"
            value={confirm}
            onChange={(e) => setConfirm(e.target.value)}
            placeholder={modelName}
          />
        </label>
      )}
      <button type="button" onClick={start} disabled={!canStart || busy || Boolean(session)}>
        세션 시작
      </button>
      {session && (
        <p data-testid="profile-phase">
          {session.name} · {session.phase}
          {session.mode ? ` · ${session.mode}` : ""}
        </p>
      )}
      <button type="button" onClick={warmup} disabled={!ready || busy}>
        워밍업
      </button>
      <label>
        측정 요청
        <textarea
          aria-label="측정 요청"
          rows={8}
          value={requestText}
          onChange={(e) => setRequestText(e.target.value)}
        />
      </label>
      <button type="button" onClick={capture} disabled={!ready || !warmed || busy}>
        녹화
      </button>
      {responseText && <pre data-testid="profile-response">{responseText}</pre>}
      <ul>
        {files.map((file) => (
          <li key={file}>
            <button type="button" onClick={() => download(file)}>
              {file} 다운로드
            </button>
          </li>
        ))}
      </ul>
      <button type="button" onClick={stop} disabled={!session || busy}>
        세션 종료
      </button>
    </section>
  );
}

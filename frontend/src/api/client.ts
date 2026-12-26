import type { components, operations } from "./schema";

export type Schemas = components["schemas"];

export class ApiClientError extends Error {
  readonly status: number;
  readonly code: string;
  readonly details: string[];

  constructor(status: number, body: Schemas["ErrorBody"]) {
    super(body.message);
    this.name = "ApiClientError";
    this.status = status;
    this.code = body.code;
    this.details = body.details ?? [];
  }
}

export const SESSION_TOKEN_KEY = "nopsy_admin_token";

export function getStoredToken(): string | null {
  return window.sessionStorage.getItem(SESSION_TOKEN_KEY);
}

export function setStoredToken(token: string | null): void {
  if (token) {
    window.sessionStorage.setItem(SESSION_TOKEN_KEY, token);
  } else {
    window.sessionStorage.removeItem(SESSION_TOKEN_KEY);
  }
}

export interface RequestOptions {
  method?: string;
  ifMatch?: string | null;
  body?: unknown;
  tokenOverride?: string;
  signal?: AbortSignal;
}

export async function apiRequest<T>(path: string, opts: RequestOptions = {}): Promise<T> {
  const token = opts.tokenOverride ?? getStoredToken();
  const headers: Record<string, string> = {
    accept: "application/json",
  };
  if (token) {
    headers.authorization = `Bearer ${token}`;
  }
  if (opts.ifMatch) {
    headers["if-match"] = opts.ifMatch;
  }
  if (opts.body !== undefined) {
    headers["content-type"] = "application/json";
  }

  const resp = await fetch(path, {
    method: opts.method ?? "GET",
    headers,
    body: opts.body !== undefined ? JSON.stringify(opts.body) : undefined,
    signal: opts.signal,
  });

  if (!resp.ok) {
    let errBody: Schemas["ErrorBody"] = {
      code: `http_${resp.status}`,
      message: `HTTP ${resp.status}`,
      details: [],
    };
    try {
      const parsed = (await resp.json()) as Partial<Schemas["ErrorEnvelope"]>;
      if (parsed.error) {
        errBody = {
          code: parsed.error.code,
          message: parsed.error.message,
          details: parsed.error.details ?? [],
        };
      }
    } catch {
      // non-JSON error body
    }
    throw new ApiClientError(resp.status, errBody);
  }

  return (await resp.json()) as T;
}

function buildQuery(params: Record<string, string | number | undefined | null>): string {
  const usp = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (v !== undefined && v !== null && v !== "") {
      usp.set(k, String(v));
    }
  }
  const s = usp.toString();
  return s ? `?${s}` : "";
}

export const adminApi = {
  verifyToken: (token: string) =>
    apiRequest<Schemas["EndpointsResponse"]>("/api/admin/v1/endpoints", { tokenOverride: token }),

  getGatewayMonitoring: (query?: operations["get_gateway_monitoring"]["parameters"]["query"]) =>
    apiRequest<Schemas["GatewayMonitoringResponse"]>(
      `/api/admin/v1/monitoring/gateway${buildQuery({
        since_unix_ms: query?.since_unix_ms,
        group_by: query?.group_by,
      })}`,
    ),

  getNpuMonitoring: (sinceUnixMs?: number) =>
    apiRequest<Schemas["NpuMonitoringResponse"]>(
      `/api/admin/v1/monitoring/npu${buildQuery({ since_unix_ms: sinceUnixMs })}`,
    ),

  getPlacementMonitoring: (sinceUnixMs?: number) =>
    apiRequest<Schemas["PlacementMonitoringResponse"]>(
      `/api/admin/v1/monitoring/placement${buildQuery({ since_unix_ms: sinceUnixMs })}`,
    ),

  listEndpoints: () => apiRequest<Schemas["EndpointsResponse"]>("/api/admin/v1/endpoints"),

  getUsage: (query: NonNullable<operations["get_usage"]["parameters"]["query"]>) =>
    apiRequest<Schemas["UsageResponse"]>(
      `/api/admin/v1/usage${buildQuery({
        from: query.from,
        to: query.to,
        tenant_id: query.tenant_id,
        key_id: query.key_id,
        model: query.model,
        group_by: query.group_by,
      })}`,
    ),

  listKeys: () => apiRequest<Schemas["KeysListResponse"]>("/api/admin/v1/keys"),

  createKey: (body: Schemas["CreateKeyRequest"], ifMatch?: string | null) =>
    apiRequest<Schemas["KeyIssuedResponse"]>("/api/admin/v1/keys", {
      method: "POST",
      body,
      ifMatch,
    }),

  patchKey: (keyId: string, body: Schemas["PatchKeyRequest"], ifMatch?: string | null) =>
    apiRequest<Schemas["KeyDetailResponse"]>(`/api/admin/v1/keys/${encodeURIComponent(keyId)}`, {
      method: "PATCH",
      body,
      ifMatch,
    }),

  rotateKey: (keyId: string, ifMatch?: string | null) =>
    apiRequest<Schemas["KeyIssuedResponse"]>(
      `/api/admin/v1/keys/${encodeURIComponent(keyId)}/rotate`,
      { method: "POST", ifMatch },
    ),

  deleteKey: (keyId: string, ifMatch?: string | null) =>
    apiRequest<Schemas["KeyDeletedResponse"]>(`/api/admin/v1/keys/${encodeURIComponent(keyId)}`, {
      method: "DELETE",
      ifMatch,
    }),

  getVirtualModels: () => apiRequest<Schemas["VirtualModelsResponse"]>("/api/admin/v1/virtual-models"),

  putVirtualModels: (body: Schemas["PutVirtualModelsRequest"], ifMatch?: string | null) =>
    apiRequest<Schemas["VirtualModelsResponse"]>("/api/admin/v1/virtual-models", {
      method: "PUT",
      body,
      ifMatch,
    }),

  listModels: () => apiRequest<Schemas["ModelsListResponse"]>("/api/admin/v1/models"),

  createModel: (body: Schemas["CreateModelRequest"]) =>
    apiRequest<Schemas["ModelDetailResponse"]>("/api/admin/v1/models", {
      method: "POST",
      body,
    }),

  updateModel: (name: string, body: Schemas["UpdateModelRequest"], ifMatch?: string | null) =>
    apiRequest<Schemas["ModelDetailResponse"]>(`/api/admin/v1/models/${encodeURIComponent(name)}`, {
      method: "PUT",
      body,
      ifMatch,
    }),

  deleteModel: (name: string, confirm: string, ifMatch?: string | null) =>
    apiRequest<Schemas["ModelDeletedResponse"]>(`/api/admin/v1/models/${encodeURIComponent(name)}`, {
      method: "DELETE",
      body: { confirm } satisfies Schemas["ConfirmRequest"],
      ifMatch,
    }),

  moveModel: (name: string, cards: string[], ifMatch?: string | null) =>
    apiRequest<Schemas["MoveModelResponse"]>(
      `/api/admin/v1/models/${encodeURIComponent(name)}/move`,
      {
        method: "POST",
        body: { cards } satisfies Schemas["MoveModelRequest"],
        ifMatch,
      },
    ),

  getGatewayConfig: () => apiRequest<Schemas["GatewayConfigResponse"]>("/api/admin/v1/config/gateway"),

  getPlacementSpecs: () => apiRequest<Schemas["PlacementSpecsResponse"]>("/api/admin/v1/placement/specs"),

  putPlacementSpecs: (body: Schemas["PutPlacementSpecsRequest"], ifMatch?: string | null) =>
    apiRequest<Schemas["PlacementSpecsResponse"]>("/api/admin/v1/placement/specs", {
      method: "PUT",
      body,
      ifMatch,
    }),

  getPlacementDefrag: () =>
    apiRequest<Schemas["PlacementDefragResponse"]>("/api/admin/v1/placement/defrag"),

  listProfiles: () => apiRequest<Schemas["ProfilesResponse"]>("/api/admin/v1/profiles"),

  createProfile: (body: Schemas["CreateProfileRequest"]) =>
    apiRequest<Schemas["ProfileView"]>("/api/admin/v1/profiles", { method: "POST", body }),

  warmupProfile: (name: string) =>
    apiRequest<Schemas["ProfileView"]>(`/api/admin/v1/profiles/${encodeURIComponent(name)}/warmup`, {
      method: "POST",
    }),

  captureProfile: (name: string, body: Schemas["CaptureRequest"]) =>
    apiRequest<Schemas["CaptureResponse"]>(`/api/admin/v1/profiles/${encodeURIComponent(name)}/capture`, {
      method: "POST",
      body,
    }),

  listProfileFiles: (name: string) =>
    apiRequest<Schemas["ProfileFilesResponse"]>(`/api/admin/v1/profiles/${encodeURIComponent(name)}/files`),

  deleteProfile: (name: string) =>
    apiRequest<{ deleted: string }>(`/api/admin/v1/profiles/${encodeURIComponent(name)}`, { method: "DELETE" }),

  putPlacementDefrag: (body: Schemas["PutPlacementDefragRequest"], ifMatch?: string | null) =>
    apiRequest<Schemas["PlacementDefragResponse"]>("/api/admin/v1/placement/defrag", {
      method: "PUT",
      body,
      ifMatch,
    }),
};

export interface CircuitStreamHandle {
  close: () => void;
}

export function subscribeCircuitStream(
  onEvent: (ev: Schemas["SequencedCircuitEvent"]) => void,
  opts?: { initialLastEventId?: number; onUnauthorized?: () => void },
): CircuitStreamHandle {
  const controller = new AbortController();
  let closed = false;
  let lastId = opts?.initialLastEventId;

  const run = async () => {
    while (!closed) {
      const token = getStoredToken();
      if (!token) {
        return;
      }
      const headers: Record<string, string> = {
        accept: "text/event-stream",
        authorization: `Bearer ${token}`,
      };
      if (lastId !== undefined) {
        headers["last-event-id"] = String(lastId);
      }

      try {
        const resp = await fetch("/api/admin/v1/events/circuit", {
          method: "GET",
          headers,
          signal: controller.signal,
        });
        if (resp.status === 401) {
          opts?.onUnauthorized?.();
          return;
        }
        if (!resp.ok || !resp.body) {
          break;
        }
        const reader = resp.body.getReader();
        const decoder = new TextDecoder();
        let buffer = "";
        while (!closed) {
          const { value, done } = await reader.read();
          if (done) {
            break;
          }
          buffer += decoder.decode(value, { stream: true });
          let boundary = buffer.indexOf("\n\n");
          while (boundary !== -1) {
            const frame = buffer.slice(0, boundary);
            buffer = buffer.slice(boundary + 2);
            let frameId: number | undefined;
            const dataLines: string[] = [];
            for (const rawLine of frame.split("\n")) {
              const line = rawLine.replace(/\r$/, "");
              if (line.startsWith("id:")) {
                const parsedId = Number(line.slice(3).trim());
                if (!Number.isNaN(parsedId)) {
                  frameId = parsedId;
                }
              } else if (line.startsWith("data:")) {
                dataLines.push(line.slice(5).trim());
              }
            }
            if (dataLines.length > 0) {
              try {
                const payload = JSON.parse(dataLines.join("\n")) as Schemas["SequencedCircuitEvent"];
                lastId = frameId ?? payload.seq;
                onEvent(payload);
              } catch {
                // ignore keep-alive or malformed frame
              }
            }
            boundary = buffer.indexOf("\n\n");
          }
        }
      } catch {
        if (closed) {
          return;
        }
      }

      if (!closed) {
        await new Promise((resolve) => setTimeout(resolve, 1500));
      }
    }
  };

  void run();

  return {
    close: () => {
      closed = true;
      controller.abort();
    },
  };
}

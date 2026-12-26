import { createServer } from "node:http";
import { readFileSync, existsSync, statSync } from "node:fs";
import { resolve, extname, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const distDir = resolve(root, "dist");
const PORT = 4179;
const TOKEN = "e2e-admin-secret";
const T0 = Date.now();

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".svg": "image/svg+xml",
  ".json": "application/json",
};

function makeSeries() {
  const out = [];
  for (let i = 30; i >= 1; i -= 1) {
    out.push({
      scraped_at_unix_ms: T0 - i * 60_000,
      window_secs: 5,
      partial: false,
      rps: 10 + (30 - i) * 0.5,
      tokens_per_sec: 250 + (30 - i) * 10,
      inflight_streams: 3,
      status_ratios: { "2xx": 0.98, "5xx": 0.02 },
      cache_ratios: { HIT_L1: 0.35, MISS: 0.65 },
      cache_hit_ratio: 0.35,
      duration_p50_ms: 110,
      duration_p95_ms: 280,
      ttft_p50_ms: 40,
      ttft_p95_ms: 85,
      guardrail_ratios: { ALLOW: 1.0 },
      quota_rejection_rps: 0,
      quota_rejection_ratios: {},
      fallback_rps: 0,
      fallback_ratio: 0,
      groups: {
        "exaone-3.5-32b": {
          rps: 10 + (30 - i) * 0.5,
          tokens_per_sec: 250,
          error_ratio: 0.02,
          cache_hit_ratio: 0.35,
          duration_p50_ms: 110,
          duration_p95_ms: 280,
          ttft_p50_ms: 40,
          ttft_p95_ms: 85,
        },
      },
    });
  }
  return out;
}

let gwSeries = makeSeries();
let keys = [
  {
    key_id: "vk_seed",
    tenant_id: "ten_seed",
    allowed_models: ["exaone-3.5-32b"],
    rpm_limit: 60,
    tpm_limit: 100000,
    max_concurrent_streams: 4,
    daily_token_budget: 500000,
    guard_policy_id: null,
    semantic_cache_enabled: true,
    today_requests: 20,
    today_tokens: 50000,
    today_cache_hits: 5,
    budget_used_ratio: 0.1,
    inflight: 1,
  },
];
let endpoints = [
  {
    endpoint_id: "ep-exaone-0",
    node_name: "npu-node-1",
    pod_name: "exaone-0",
    model_name: "exaone-3.5-32b",
    serving_role: "agg",
    backend_endpoint: "http://10.0.0.11:8000",
    npu_product: "RBLN-CA25",
    model_impl: "transformers",
    allocated_devices: [],
    vllm_queue_waiting: 1,
    vllm_kv_cache_usage_pct: 42.0,
    routing_state: "HEALTHY",
    weight_multiplier: 1.0,
    updated_at_unix_ms: T0,
  },
];
let profile = null;
let models = [
  {
    name: "exaone",
    namespace: "nopsy-serving",
    resource_version: "rv-m-1",
    annotations: {},
    in_catalog: true,
    spec: {
      servedModelName: "exaone-3.5-32b",
      source: { hfId: "LGAI-EXAONE/EXAONE-3.5-32B-Instruct", revision: null },
      task: "chat",
      modalities: ["text"],
      image: "rebellions/vllm-rbln:0.12.0",
      npu: { product: "RBLN-CA25", devicesPerReplica: 4, samePcieRoot: false },
      replicas: 1,
      engine: {
        modelImpl: "transformers",
        maxModelLen: 8192,
        blockSize: 4096,
        maxNumBatchedTokens: 512,
        maxNumSeqs: 4,
        parallelism: null,
        kvCache: null,
        mmLimits: null,
        extraArgs: [],
      },
      compileCache: { storageClassName: null, size: "50Gi" },
      resources: null,
      disaggregation: null,
      placement: null,
    },
    status: {
      phase: "Ready",
      readyReplicas: 1,
      observedSpecHash: "h1",
      message: null,
      conditions: [],
      placement: {
        specKey: "sk1",
        revision: 1,
        selected: {
          product: "RBLN-CA25",
          groupSize: 4,
          replicas: 1,
          spansCards: false,
          cards: ["n1-card0"],
          nodes: ["npu-node-1"],
          rationale: "best-fit",
        },
        attempts: [],
        failedSizes: [],
        report: {
          verdict: "Pass",
          kvUsagePct: 42.0,
          preemptions: 0,
          ttftP95Ms: 85.0,
          itlP95Ms: 15.0,
          notes: [],
        },
        moving: false,
        message: null,
        conditions: [],
      },
    },
  },
];
let circuitHistory = [];
let nextSeq = 1;
const sseClients = new Set();

function readJson(req) {
  return new Promise((resolvePromise) => {
    let raw = "";
    req.on("data", (chunk) => {
      raw += chunk;
    });
    req.on("end", () => {
      try {
        resolvePromise(raw ? JSON.parse(raw) : {});
      } catch {
        resolvePromise({});
      }
    });
  });
}

function sendJson(res, status, obj) {
  res.writeHead(status, { "content-type": "application/json" });
  res.end(JSON.stringify(obj));
}

const server = createServer(async (req, res) => {
  const url = new URL(req.url ?? "/", `http://127.0.0.1:${PORT}`);
  const { pathname, searchParams } = url;

  if (pathname === "/healthz") {
    res.writeHead(200);
    res.end("ok");
    return;
  }

  // E2E helper endpoint to inject a live circuit event
  if (pathname === "/__test/circuit" && req.method === "POST") {
    const body = await readJson(req);
    const ev = {
      seq: nextSeq++,
      endpoint_id: body.endpoint_id ?? "ep-exaone-0",
      reason: body.reason ?? "TDR_EVENT",
      at_unix_ms: T0 - 60_000,
    };
    circuitHistory.push(ev);
    endpoints = endpoints.map((ep) =>
      ep.endpoint_id === ev.endpoint_id
        ? { ...ep, routing_state: "CIRCUIT_OPEN", weight_multiplier: 0.0 }
        : ep,
    );
    const frame = `id: ${ev.seq}\nevent: circuit\ndata: ${JSON.stringify(ev)}\n\n`;
    for (const client of sseClients) {
      client.write(frame);
    }
    sendJson(res, 200, ev);
    return;
  }

  if (pathname.startsWith("/api/admin/v1/")) {
    if (req.headers.authorization !== `Bearer ${TOKEN}`) {
      sendJson(res, 401, {
        error: { code: "unauthorized", message: "invalid bearer token", details: [] },
      });
      return;
    }

    if (pathname === "/api/admin/v1/events/circuit" && req.method === "GET") {
      res.writeHead(200, {
        "content-type": "text/event-stream",
        "cache-control": "no-cache",
        connection: "keep-alive",
      });
      const lastId = Number(req.headers["last-event-id"] ?? "0");
      for (const ev of circuitHistory) {
        if (ev.seq > lastId) {
          res.write(`id: ${ev.seq}\nevent: circuit\ndata: ${JSON.stringify(ev)}\n\n`);
        }
      }
      sseClients.add(res);
      req.on("close", () => sseClients.delete(res));
      return;
    }

    if (pathname === "/api/admin/v1/monitoring/gateway") {
      const since = searchParams.get("since_unix_ms");
      const filtered = since
        ? gwSeries.filter((p) => p.scraped_at_unix_ms > Number(since))
        : gwSeries;
      sendJson(res, 200, { retention_secs: 1800, scrape_interval_secs: 5, series: filtered });
      return;
    }

    if (pathname === "/api/admin/v1/monitoring/npu") {
      sendJson(res, 200, {
        retention_secs: 1800,
        scrape_interval_secs: 5,
        series: [
          {
            scraped_at_unix_ms: T0 - 5_000,
            window_secs: 5,
            partial: false,
            devices: [],
            endpoints: endpoints.map((e) => ({
              endpoint_id: e.endpoint_id,
              model: e.model_name,
              queue_waiting: e.vllm_queue_waiting,
              kv_cache_usage_percent: e.vllm_kv_cache_usage_pct,
              routing_state: e.routing_state,
            })),
          },
        ],
      });
      return;
    }

    if (pathname === "/api/admin/v1/monitoring/placement") {
      sendJson(res, 200, {
        retention_secs: 1800,
        scrape_interval_secs: 5,
        series: [
          {
            scraped_at_unix_ms: T0 - 5_000,
            window_secs: 5,
            partial: false,
            models: [],
            nodes: [{ node: "npu-node-1", product: "RBLN-CA25", free_devices: 4 }],
            products: [{ product: "RBLN-CA25", stranded_devices: 0, whole_free_cards: 1 }],
          },
        ],
      });
      return;
    }

    if (pathname === "/api/admin/v1/endpoints") {
      sendJson(res, 200, { endpoints });
      return;
    }

    if (pathname === "/api/admin/v1/keys" && req.method === "GET") {
      sendJson(res, 200, { resource_version: "rv-k-1", keys });
      return;
    }

    if (pathname === "/api/admin/v1/keys" && req.method === "POST") {
      const body = await readJson(req);
      const id = body.key_id || `vk_${keys.length + 1}`;
      const newKey = {
        key_id: id,
        tenant_id: body.tenant_id,
        allowed_models: body.allowed_models ?? ["*"],
        rpm_limit: body.rpm_limit,
        tpm_limit: body.tpm_limit,
        max_concurrent_streams: body.max_concurrent_streams,
        daily_token_budget: body.daily_token_budget ?? null,
        guard_policy_id: null,
        semantic_cache_enabled: Boolean(body.semantic_cache_enabled),
        today_requests: 0,
        today_tokens: 0,
        today_cache_hits: 0,
        budget_used_ratio: null,
        inflight: 0,
      };
      keys = [...keys, newKey];
      sendJson(res, 201, {
        resource_version: "rv-k-2",
        key: newKey,
        token: `nopsy_${id}_deadbeefcafebabe0123456789abcdef`,
      });
      return;
    }

    if (pathname === "/api/admin/v1/profiles" && req.method === "GET") {
      sendJson(res, 200, { profiles: profile ? [profile] : [] });
      return;
    }
    if (pathname === "/api/admin/v1/profiles" && req.method === "POST") {
      const body = await readJson(req);
      if (body.confirm !== body.model) {
        sendJson(res, 400, { error: { code: "validation_failed", message: "confirm", details: [] } });
        return;
      }
      profile = {
        name: "session",
        model: body.model,
        role: body.role,
        phase: "Ready",
        mode: "drain",
        pod: "session-pod",
        warmup_done: false,
        captured: false,
        message: null,
        needs_confirm: true,
      };
      sendJson(res, 201, profile);
      return;
    }
    if (pathname === "/api/admin/v1/profiles/session/warmup" && req.method === "POST") {
      profile = { ...profile, warmup_done: true };
      sendJson(res, 200, profile);
      return;
    }
    if (pathname === "/api/admin/v1/profiles/session/capture" && req.method === "POST") {
      profile = { ...profile, captured: true, warmup_done: true };
      sendJson(res, 200, { response: { ok: true } });
      return;
    }
    if (pathname === "/api/admin/v1/profiles/session/files" && req.method === "GET") {
      sendJson(res, 200, { files: profile?.captured ? ["rbln_0.pb"] : [] });
      return;
    }
    if (pathname === "/api/admin/v1/profiles/session/files/rbln_0.pb" && req.method === "GET") {
      res.writeHead(200, { "content-type": "application/octet-stream" });
      res.end("pb");
      return;
    }
    if (pathname === "/api/admin/v1/profiles/session" && req.method === "DELETE") {
      profile = null;
      sendJson(res, 200, { deleted: "session" });
      return;
    }

    if (pathname === "/api/admin/v1/models" && req.method === "GET") {
      sendJson(res, 200, {
        catalog: [
          {
            name: "exaone-3.5-32b",
            task: "chat",
            modalities: ["text"],
            model_impl: "transformers",
            max_model_len: 8192,
            sub_block_size: null,
            mm_limits: null,
            pool_endpoint: null,
          },
        ],
        models,
      });
      return;
    }

    if (pathname.startsWith("/api/admin/v1/models/") && req.method === "DELETE") {
      const name = decodeURIComponent(pathname.split("/").pop());
      const body = await readJson(req);
      if (body.confirm !== name) {
        sendJson(res, 400, {
          error: { code: "validation_failed", message: "confirm mismatch", details: [] },
        });
        return;
      }
      models = models.filter((m) => m.name !== name);
      sendJson(res, 200, { deleted: name });
      return;
    }

    sendJson(res, 200, {});
    return;
  }

  // Serve built SPA static files + index.html fallback
  let filePath = resolve(distDir, pathname.slice(1) || "index.html");
  if (!existsSync(filePath) || statSync(filePath).isDirectory()) {
    filePath = resolve(distDir, "index.html");
  }
  const content = readFileSync(filePath);
  const mime = MIME[extname(filePath)] ?? "application/octet-stream";
  res.writeHead(200, { "content-type": mime });
  res.end(content);
});

server.listen(PORT, "127.0.0.1", () => {
  console.log(`Mock admin server listening on http://127.0.0.1:${PORT}`);
});

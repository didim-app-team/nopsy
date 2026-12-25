import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "../App";
import { SESSION_TOKEN_KEY, subscribeCircuitStream } from "../api/client";
import { latestSampleMs, mergeTimeSeries } from "../state/timeseries";
import type { Schemas } from "../api/client";

const T0 = 1_798_156_800_000;

function makeGwSample(at: number, rps: number, partial = false): Schemas["GatewaySampleView"] {
  return {
    scraped_at_unix_ms: at,
    window_secs: 5,
    partial,
    rps,
    tokens_per_sec: rps * 20,
    inflight_streams: 2,
    status_ratios: { "2xx": 0.95, "5xx": 0.05 },
    cache_ratios: { HIT_L1: 0.4, MISS: 0.6 },
    cache_hit_ratio: 0.4,
    duration_p50_ms: 120,
    duration_p95_ms: 340,
    ttft_p50_ms: 45,
    ttft_p95_ms: 90,
    guardrail_ratios: { ALLOW: 1.0 },
    quota_rejection_rps: 0,
    quota_rejection_ratios: {},
    fallback_rps: 0,
    fallback_ratio: 0,
    groups: {},
  };
}

describe("mergeTimeSeries pure sliding window", () => {
  it("merges initial 30m history and incremental since_unix_ms points while evicting stale/overflow items", () => {
    const initial = [
      makeGwSample(T0 - 20_000, 1.0),
      makeGwSample(T0 - 15_000, 2.0),
      makeGwSample(T0 - 10_000, 3.0),
    ];
    expect(latestSampleMs(initial)).toBe(T0 - 10_000);

    const inc = [makeGwSample(T0 - 5_000, 4.0), makeGwSample(T0, 5.0)];
    // retention 15s, maxPoints 3 -> keeps T0-10s, T0-5s, T0
    const merged = mergeTimeSeries(initial, inc, 15, 3, T0);
    expect(merged.map((p) => p.rps)).toEqual([3.0, 4.0, 5.0]);
  });
});

describe("Nopsy Admin Console SPA", () => {
  const fetchMock = vi.fn();

  beforeEach(() => {
    window.sessionStorage.clear();
    window.localStorage.clear();
    vi.stubGlobal("fetch", fetchMock);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    fetchMock.mockReset();
  });

  function mockDefaultApi(opts?: { partialMonitoring?: boolean; staleVirtualModelRv?: boolean }) {
    const gwInitial: Schemas["GatewayMonitoringResponse"] = {
      retention_secs: 1800,
      scrape_interval_secs: 5,
      series: [
        makeGwSample(T0 - 10_000, 12.5, false),
        makeGwSample(T0 - 5_000, 15.0, opts?.partialMonitoring ?? false),
      ],
    };
    const npuInitial: Schemas["NpuMonitoringResponse"] = {
      retention_secs: 1800,
      scrape_interval_secs: 5,
      series: [
        {
          scraped_at_unix_ms: T0 - 5_000,
          window_secs: 5,
          partial: opts?.partialMonitoring ?? false,
          devices: [
            {
              endpoint_id: "ep-0",
              model: "exaone-3.5-32b",
              device: "rbln0",
              uuid: "u-0",
              utilization: 78.5,
              temperature_c: 62,
              power_w: 130,
              memory_used_bytes: 8_589_934_592,
              memory_total_bytes: 17_179_869_184,
              up: true,
            },
          ],
          endpoints: [
            {
              endpoint_id: "ep-0",
              model: "exaone-3.5-32b",
              queue_waiting: 1,
              kv_cache_usage_percent: 48,
              routing_state: "HEALTHY",
            },
          ],
        },
      ],
    };
    const plInitial: Schemas["PlacementMonitoringResponse"] = {
      retention_secs: 1800,
      scrape_interval_secs: 5,
      series: [
        {
          scraped_at_unix_ms: T0 - 5_000,
          window_secs: 5,
          partial: false,
          models: [],
          nodes: [{ node: "n1", product: "RBLN-CA25", free_devices: 4 }],
          products: [{ product: "RBLN-CA25", stranded_devices: 0, whole_free_cards: 1 }],
        },
      ],
    };

    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      const method = (init?.method ?? "GET").toUpperCase();
      const auth = new Headers(init?.headers).get("authorization");
      if (auth !== "Bearer adm_valid") {
        return new Response(
          JSON.stringify({ error: { code: "unauthorized", message: "invalid token", details: [] } }),
          { status: 401, headers: { "content-type": "application/json" } },
        );
      }

      if (url.startsWith("/api/admin/v1/events/circuit")) {
        const enc = new TextEncoder();
        const stream = new ReadableStream({
          start(controller) {
            controller.enqueue(
              enc.encode(
                `id: 1\nevent: circuit\ndata: ${JSON.stringify({
                  seq: 1,
                  endpoint_id: "ep-0",
                  reason: "TDR_EVENT",
                  at_unix_ms: T0 - 5_000,
                })}\n\n`,
              ),
            );
          },
        });
        return new Response(stream, {
          status: 200,
          headers: { "content-type": "text/event-stream" },
        });
      }
      if (url.startsWith("/api/admin/v1/monitoring/gateway")) {
        if (url.includes("since_unix_ms=")) {
          return Response.json({
            retention_secs: 1800,
            scrape_interval_secs: 5,
            series: [makeGwSample(T0, 18.0, opts?.partialMonitoring ?? false)],
          });
        }
        return Response.json(gwInitial);
      }
      if (url.startsWith("/api/admin/v1/monitoring/npu")) {
        return Response.json(npuInitial);
      }
      if (url.startsWith("/api/admin/v1/monitoring/placement")) {
        return Response.json(plInitial);
      }
      if (url.startsWith("/api/admin/v1/endpoints")) {
        return Response.json({
          endpoints: [
            {
              endpoint_id: "ep-0",
              node_name: "node-1",
              pod_name: "exaone-0",
              model_name: "exaone-3.5-32b",
              serving_role: "agg",
              backend_endpoint: "http://10.0.0.1:8000",
              npu_product: "RBLN-CA25",
              model_impl: "transformers",
              allocated_devices: [],
              vllm_queue_waiting: 1,
              vllm_kv_cache_usage_pct: 48,
              routing_state: "HEALTHY",
              weight_multiplier: 1.0,
              updated_at_unix_ms: T0 - 2_000,
            },
          ],
        });
      }
      if (url === "/api/admin/v1/keys" && method === "GET") {
        return Response.json({
          resource_version: "rv-keys-1",
          keys: [
            {
              key_id: "vk_existing",
              tenant_id: "ten_alpha",
              allowed_models: ["exaone-3.5-32b"],
              rpm_limit: 60,
              tpm_limit: 100_000,
              max_concurrent_streams: 4,
              daily_token_budget: 1_000_000,
              guard_policy_id: null,
              semantic_cache_enabled: true,
              today_requests: 12,
              today_tokens: 250_000,
              today_cache_hits: 4,
              budget_used_ratio: 0.25,
              inflight: 1,
            },
          ],
        });
      }
      if (url === "/api/admin/v1/keys" && method === "POST") {
        const body = JSON.parse(String(init?.body ?? "{}"));
        if (body.rpm_limit <= 0) {
          return new Response(
            JSON.stringify({
              error: {
                code: "validation_failed",
                message: "rpm_limit must be >= 1",
                details: ["rpm_limit must be >= 1"],
              },
            }),
            { status: 400, headers: { "content-type": "application/json" } },
          );
        }
        return new Response(
          JSON.stringify({
            resource_version: "rv-keys-2",
            token: "nopsy_vk_new_0123456789abcdef0123456789abcdef",
            key: {
              key_id: "vk_new",
              tenant_id: body.tenant_id,
              allowed_models: body.allowed_models ?? ["*"],
              rpm_limit: body.rpm_limit,
              tpm_limit: body.tpm_limit,
              max_concurrent_streams: body.max_concurrent_streams,
              daily_token_budget: body.daily_token_budget ?? null,
              guard_policy_id: null,
              semantic_cache_enabled: false,
              today_requests: 0,
              today_tokens: 0,
              today_cache_hits: 0,
              budget_used_ratio: null,
              inflight: 0,
            },
          }),
          { status: 201, headers: { "content-type": "application/json" } },
        );
      }
      if (url === "/api/admin/v1/virtual-models" && method === "GET") {
        return Response.json({
          resource_version: opts?.staleVirtualModelRv ? "stale-rv" : "rv-vm-1",
          virtual_models: [
            {
              name: "chat-auto",
              task: "chat",
              max_fallback_attempts: 2,
              rules: [],
              default_targets: [{ model: "exaone-3.5-32b", tier: 0, weight: 1 }],
            },
          ],
        });
      }
      if (url === "/api/admin/v1/virtual-models" && method === "PUT") {
        const ifMatch = new Headers(init?.headers).get("if-match");
        if (ifMatch === "stale-rv") {
          return new Response(
            JSON.stringify({
              error: {
                code: "conflict",
                message: "resourceVersion mismatch",
                details: [],
              },
            }),
            { status: 409, headers: { "content-type": "application/json" } },
          );
        }
        return new Response(
          JSON.stringify({
            error: {
              code: "validation_failed",
              message: "target `unknown-model` is not in catalog",
              details: ["virtual model `chat-auto` references unknown model `unknown-model`"],
            },
          }),
          { status: 400, headers: { "content-type": "application/json" } },
        );
      }
      if (url === "/api/admin/v1/models" && method === "GET") {
        return Response.json({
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
          models: [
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
                observedSpecHash: "abc123",
                message: null,
                conditions: [],
                placement: {
                  specKey: "sk1",
                  revision: 2,
                  selected: {
                    product: "RBLN-CA25",
                    groupSize: 4,
                    replicas: 1,
                    spansCards: false,
                    cards: ["n1-card0"],
                    nodes: ["node-1"],
                    rationale: "best-fit in-card",
                  },
                  attempts: [],
                  failedSizes: [],
                  report: {
                    verdict: "Pass",
                    kvUsagePct: 48,
                    preemptions: 0,
                    ttftP95Ms: 92,
                    itlP95Ms: 16,
                    notes: [],
                  },
                  moving: false,
                  message: null,
                  conditions: [],
                },
              },
            },
          ],
        });
      }
      return Response.json({});
    });
  }

  it("stores token only in sessionStorage, renders 30m chart + partial warning, and displays one-time issued key token", async () => {
    mockDefaultApi({ partialMonitoring: true });
    const user = userEvent.setup();
    render(<App />);

    // 로그인 전 토큰 입력 폼
    const tokenInput = screen.getByPlaceholderText(/관리자 Bearer 토큰/i);
    await user.type(tokenInput, "adm_valid");
    await user.click(screen.getByRole("button", { name: /접속/i }));

    await waitFor(() => {
      expect(window.sessionStorage.getItem(SESSION_TOKEN_KEY)).toBe("adm_valid");
    });
    expect(window.localStorage.getItem(SESSION_TOKEN_KEY)).toBeNull();

    // 개요 진입 후 모니터링 화면 이동 -> 30분 시계열 차트 + partial 경고 표시 확인
    await user.click(screen.getByRole("button", { name: /모니터링/i }));
    expect(await screen.findByRole("alert")).toHaveTextContent(/일부 스크레이프 대상/i);
    expect(screen.getByTestId("gateway-rps-chart")).toBeInTheDocument();

    // 키 화면 이동 -> 키 발급 시 1회용 평문 토큰 모달 노출, 닫은 뒤에는 재노출 없음
    await user.click(screen.getByRole("button", { name: /^키$/i }));
    expect(await screen.findByText("vk_existing")).toBeInTheDocument();

    await user.type(screen.getByLabelText(/테넌트 ID/i), "ten_beta");
    await user.click(screen.getByRole("button", { name: /키 발급/i }));

    const modal = await screen.findByRole("dialog", { name: /발급된 토큰/i });
    expect(within(modal).getByText("nopsy_vk_new_0123456789abcdef0123456789abcdef")).toBeInTheDocument();

    await user.click(within(modal).getByRole("button", { name: /확인했습니다/i }));
    expect(screen.queryByText("nopsy_vk_new_0123456789abcdef0123456789abcdef")).not.toBeInTheDocument();
  });

  it("surfaces server 400 validation details on Virtual Models and disables Model delete until exact name is typed", async () => {
    mockDefaultApi();
    window.sessionStorage.setItem(SESSION_TOKEN_KEY, "adm_valid");
    const user = userEvent.setup();
    render(<App />);

    // 가상 모델 편집 -> 저장 클릭 시 서버 400 details 표시
    await user.click(await screen.findByRole("button", { name: /가상 모델/i }));
    expect(await screen.findByDisplayValue(/chat-auto/i)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /가상 모델 저장/i }));
    expect(await screen.findByRole("alert")).toHaveTextContent(/unknown-model/i);

    // 모델 화면 -> 삭제 확인 문구 미입력 시 삭제 버튼 비활성, `exaone` 입력 시 활성
    await user.click(screen.getByRole("button", { name: /^모델$/i }));
    expect(await screen.findByText("exaone")).toBeInTheDocument();
    expect(screen.getByText("Pass")).toBeInTheDocument();

    const deleteBtn = screen.getByRole("button", { name: /모델 삭제/i });
    expect(deleteBtn).toBeDisabled();

    const confirmInput = screen.getByPlaceholderText("exaone");
    await user.type(confirmInput, "exa");
    expect(deleteBtn).toBeDisabled();
    await user.type(confirmInput, "one");
    expect(deleteBtn).toBeEnabled();
  });

  it("sends Authorization and Last-Event-ID headers on SSE stream subscription", async () => {
    window.sessionStorage.setItem(SESSION_TOKEN_KEY, "adm_valid");
    const received: Schemas["SequencedCircuitEvent"][] = [];
    const captured: { headers: Headers | null } = { headers: null };

    fetchMock.mockImplementation(async (_url: RequestInfo | URL, init?: RequestInit) => {
      captured.headers = new Headers(init?.headers);
      const enc = new TextEncoder();
      const stream = new ReadableStream({
        start(controller) {
          controller.enqueue(
            enc.encode(
              `id: 9\nevent: circuit\ndata: ${JSON.stringify({
                seq: 9,
                endpoint_id: "ep-9",
                reason: "P12",
                at_unix_ms: T0,
              })}\n\n`,
            ),
          );
          controller.close();
        },
      });
      return new Response(stream, { status: 200, headers: { "content-type": "text/event-stream" } });
    });

    const handle = subscribeCircuitStream((ev) => received.push(ev), { initialLastEventId: 8 });
    await waitFor(() => {
      expect(received).toHaveLength(1);
    });
    handle.close();
    expect(captured.headers?.get("authorization")).toBe("Bearer adm_valid");
    expect(captured.headers?.get("last-event-id")).toBe("8");
    expect(received[0].endpoint_id).toBe("ep-9");
  });

  it("displays 409 conflict on stale resourceVersion and 400 validation error on invalid key limit", async () => {
    mockDefaultApi({ staleVirtualModelRv: true });
    window.sessionStorage.setItem(SESSION_TOKEN_KEY, "adm_valid");
    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole("button", { name: /가상 모델/i }));
    expect(await screen.findByDisplayValue(/chat-auto/i)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /가상 모델 저장/i }));
    expect(await screen.findByRole("alert")).toHaveTextContent(/409 conflict/i);

    await user.click(screen.getByRole("button", { name: /^키$/i }));
    await user.type(await screen.findByLabelText(/테넌트 ID/i), "ten_err");
    const rpmInput = screen.getByLabelText(/RPM 한도/i);
    await user.clear(rpmInput);
    await user.type(rpmInput, "0");
    await user.click(screen.getByRole("button", { name: /키 발급/i }));
    expect(await screen.findByRole("alert")).toHaveTextContent(/rpm_limit must be >= 1/i);
  });
});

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

    const profileState: { current: Schemas["ProfileView"] | null } = { current: null };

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
      if (url.startsWith("/api/admin/v1/usage")) {
        return Response.json({
          from: "20261219",
          to: "20261225",
          group_by: "day",
          totals: { requests: 200, prompt_tokens: 3000, completion_tokens: 1000, total_tokens: 4000, cache_hits: 50 },
          buckets: [
            { group: "20261225", requests: 200, prompt_tokens: 3000, completion_tokens: 1000, total_tokens: 4000, cache_hits: 50 },
          ],
        });
      }
      if (url === "/api/admin/v1/placement/specs" && method === "GET") {
        const ca25 = { product: "RBLN-CA25", devicesPerCard: 4, deviceMemoryGib: 16, allowCardSplit: true, dtypes: ["bf16"] };
        return Response.json({
          resource_version: "rv-specs-1",
          defaults: [ca25, { product: "RBLN-CR13", devicesPerCard: 8, deviceMemoryGib: 32, allowCardSplit: false, dtypes: ["bf16", "fp8"] }],
          overrides: [],
          effective: [ca25],
        });
      }
      if (url === "/api/admin/v1/placement/specs" && method === "PUT") {
        const body = JSON.parse(String(init?.body ?? "{}"));
        return Response.json({
          resource_version: "rv-specs-2",
          defaults: [],
          overrides: body.products ?? [],
          effective: body.products ?? [],
        });
      }
      if (url === "/api/admin/v1/placement/defrag" && method === "GET") {
        return Response.json({
          resource_version: "rv-specs-1",
          from_configmap: false,
          defrag: { enabled: false, maxMoves: 1, minAvailable: 1 },
        });
      }
      if (url === "/api/admin/v1/config/gateway" && method === "GET") {
        return Response.json({ present: false, config: null });
      }
      if (url === "/api/admin/v1/profiles" && method === "GET") {
        return Response.json({ profiles: profileState.current ? [profileState.current] : [] });
      }
      if (url === "/api/admin/v1/profiles" && method === "POST") {
        profileState.current = {
          name: "session",
          model: "exaone",
          role: "agg",
          phase: "Ready",
          mode: "drain",
          pod: "session-pod",
          warmup_done: false,
          captured: false,
          message: null,
          needs_confirm: true,
        };
        return Response.json(profileState.current, { status: 201 });
      }
      if (url === "/api/admin/v1/profiles/session/warmup" && method === "POST") {
        if (profileState.current) profileState.current = { ...profileState.current, warmup_done: true };
        return Response.json(profileState.current);
      }
      if (url === "/api/admin/v1/profiles/session/capture" && method === "POST") {
        if (profileState.current) profileState.current = { ...profileState.current, captured: true, warmup_done: true };
        return Response.json({ response: { ok: true } });
      }
      if (url === "/api/admin/v1/profiles/session/files" && method === "GET") {
        return Response.json({ files: ["rbln_0.pb"] });
      }
      if (url === "/api/admin/v1/profiles/session" && method === "DELETE") {
        profileState.current = null;
        return Response.json({ deleted: "session" });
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
      if (url === "/api/admin/v1/models" && method === "POST") {
        const body = JSON.parse(String(init?.body ?? "{}"));
        return new Response(
          JSON.stringify({
            model: {
              name: body.name,
              namespace: "nopsy-serving",
              resource_version: "rv-m-2",
              annotations: {},
              in_catalog: false,
              spec: body.spec,
              status: { phase: "Pending", readyReplicas: 0, conditions: [] },
            },
          }),
          { status: 201, headers: { "content-type": "application/json" } },
        );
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

  it("configures vLLM engine options via structured form with live validation, extraArgs guard, JSON mode sync, and replicas=0 guard", async () => {
    mockDefaultApi();
    window.sessionStorage.setItem(SESSION_TOKEN_KEY, "adm_valid");
    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole("button", { name: /^모델$/i }));
    const editor = await screen.findByRole("region", { name: /모델 스펙 편집기/i });

    // 1) 기본 모드는 전용 폼 편집: CR13 + vllm 선택 시 병렬화·KV 캐시·extraArgs 입력 및 실시간 검증
    await user.type(within(editor).getByLabelText(/CR 이름/i), "llama3-70b");
    await user.selectOptions(within(editor).getByLabelText(/NPU 제품/i), "RBLN-CR13");
    await user.selectOptions(within(editor).getByLabelText(/실행 백엔드/i), "vllm");

    const devicesInput = within(editor).getByLabelText(/레플리카당 장치 수/i);
    await user.clear(devicesInput);
    await user.type(devicesInput, "4");

    // 초기 병렬화(1×1×1 = 1) != 장치 수(4) -> 검증 실패로 생성 버튼 비활성
    const createBtn = within(editor).getByRole("button", { name: /CR 생성/i });
    expect(within(editor).getByRole("status")).toHaveTextContent(/병렬화/);
    expect(createBtn).toBeDisabled();

    // 텐서 병렬 = 4로 맞추면 유효해짐
    const tpInput = within(editor).getByLabelText(/텐서 병렬/i);
    await user.clear(tpInput);
    await user.type(tpInput, "4");
    expect(within(editor).getByRole("status")).toHaveTextContent(/유효한 스펙/);
    expect(createBtn).toBeEnabled();

    // KV 캐시 FP8 + 메모리 이용률 + extraArgs 전용 플래그 중복 차단 확인
    await user.selectOptions(within(editor).getByLabelText(/KV 데이터 타입/i), "fp8");
    const utilInput = within(editor).getByLabelText(/NPU 메모리 이용률/i);
    await user.clear(utilInput);
    await user.type(utilInput, "0.85");

    const extraInput = within(editor).getByLabelText(/추가 vLLM 인자/i);
    await user.type(extraInput, "--tensor-parallel-size=2");
    expect(within(editor).getByRole("status")).toHaveTextContent(/extraArgs/);
    expect(createBtn).toBeDisabled();

    await user.clear(extraInput);
    await user.type(extraInput, "--enable-chunked-prefill --trust-remote-code");
    expect(within(editor).getByRole("status")).toHaveTextContent(/유효한 스펙/);
    expect(createBtn).toBeEnabled();

    // CR 생성 제출 시 폼에서 설정한 vLLM 옵션이 그대로 API 본문에 실린다
    await user.click(createBtn);
    await waitFor(() => {
      const postCall = fetchMock.mock.calls.find(
        ([u, init]) => u === "/api/admin/v1/models" && (init?.method ?? "GET").toUpperCase() === "POST",
      );
      expect(postCall).toBeDefined();
      const sent = JSON.parse(String(postCall?.[1]?.body ?? "{}"));
      expect(sent.name).toBe("llama3-70b");
      expect(sent.spec.npu.product).toBe("RBLN-CR13");
      expect(sent.spec.npu.devicesPerReplica).toBe(4);
      expect(sent.spec.engine.modelImpl).toBe("vllm");
      expect(sent.spec.engine.parallelism).toEqual({ tensor: 4, pipeline: 1, data: 1 });
      expect(sent.spec.engine.kvCache.dtype).toBe("fp8");
      expect(sent.spec.engine.kvCache.gpuMemoryUtilization).toBeCloseTo(0.85);
      expect(sent.spec.engine.extraArgs).toEqual(["--enable-chunked-prefill", "--trust-remote-code"]);
    });

    // 2) 기존 모델 수정 + JSON 편집 전환 및 replicas=0 확인 가드
    await user.click(screen.getByRole("button", { name: /스펙 편집/i }));
    expect(within(editor).getByText(/모델 수정: exaone/)).toBeInTheDocument();
    expect(within(editor).getByText(/rv-m-1/)).toBeInTheDocument();
    expect(screen.getByTestId("model-card-exaone")).toHaveClass("card-editing");

    await user.click(within(editor).getByRole("button", { name: /JSON 편집/i }));
    const textarea = within(editor).getByLabelText(/NopsyModelSpec JSON/i);
    const save = within(editor).getByRole("button", { name: /스펙 저장/i });
    expect(save).toBeEnabled();

    await user.clear(textarea);
    await user.type(textarea, "{{");
    expect(within(editor).getByRole("status")).toHaveTextContent(/JSON 오류/);
    expect(save).toBeDisabled();

    await user.clear(textarea);
    await user.type(textarea, '{{"replicas": 0}');
    expect(within(editor).getByRole("status")).toHaveTextContent(/유효/);
    const confirm = within(editor).getByLabelText(/모델명 확인/i);
    expect(save).toBeDisabled();
    await user.type(confirm, "exaone");
    expect(save).toBeEnabled();

    await user.click(within(editor).getByRole("button", { name: /취소/i }));
    expect(within(editor).getByText(/새 NopsyModel 생성/)).toBeInTheDocument();
  });

  it("edits the placement product spec table via structured form and JSON mode with live validation and defaults loader", async () => {
    mockDefaultApi();
    window.sessionStorage.setItem(SESSION_TOKEN_KEY, "adm_valid");
    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole("button", { name: /운영 설정/i }));
    const editor = await screen.findByRole("region", { name: /제품 사양표 편집기/i });
    expect(await within(editor).findByText(/rv-specs-1/)).toBeInTheDocument();
    expect(within(editor).getByText(/내장 기본값/)).toBeInTheDocument();

    const preview = within(editor).getByRole("table", { name: /현재 적용 사양/i });
    expect(within(preview).getByText("RBLN-CA25")).toBeInTheDocument();

    // 1) 폼 모드에서 카드당 장치 수를 3(2의 거듭제곱 아님)으로 바꾸면 즉시 검증 오류 및 저장 비활성
    const save = within(editor).getByRole("button", { name: /사양표 저장/i });
    expect(save).toBeEnabled();
    const devPerCard = within(editor).getByLabelText("카드당 장치 수 0");
    await user.clear(devPerCard);
    await user.type(devPerCard, "3");
    expect(within(editor).getByRole("status")).toHaveTextContent(/거듭제곱/);
    expect(save).toBeDisabled();

    // 기본값 불러오기 시 유효 복구 및 미저장 배지 표시
    await user.click(within(editor).getByRole("button", { name: /기본값 불러오기/i }));
    expect(within(editor).getByDisplayValue("RBLN-CR13")).toBeInTheDocument();
    expect(within(editor).getByText(/저장되지 않은 변경/)).toBeInTheDocument();
    expect(save).toBeEnabled();

    // 2) JSON 편집 전환 시 원문 JSON 검증 동작 유지
    await user.click(within(editor).getByRole("button", { name: /JSON 편집/i }));
    const textarea = within(editor).getByLabelText(/products JSON/i);
    expect((textarea as HTMLTextAreaElement).value).toContain("RBLN-CR13");

    await user.clear(textarea);
    await user.type(textarea, "{{");
    expect(within(editor).getByRole("status")).toHaveTextContent(/JSON 오류/);
    expect(save).toBeDisabled();

    await user.clear(textarea);
    await user.type(textarea, '{{"product": "x"}');
    expect(within(editor).getByRole("status")).toHaveTextContent(/배열/);
    expect(save).toBeDisabled();
  });

  it("lays out every screen with a page header and task-focused panels", async () => {
    mockDefaultApi();
    window.sessionStorage.setItem(SESSION_TOKEN_KEY, "adm_valid");
    const user = userEvent.setup();
    render(<App />);

    // 개요: 페이지 헤더 + 마지막 수집 시각
    expect(await screen.findByRole("heading", { level: 2, name: "클러스터 개요" })).toBeInTheDocument();
    expect(await screen.findByText(/마지막 수집/)).toBeInTheDocument();

    // 키: 발급 패널(사이드) + 목록, 인라인 수정은 취소 가능
    await user.click(screen.getByRole("button", { name: /^키$/i }));
    const issuePanel = await screen.findByRole("region", { name: /새 키 발급/ });
    expect(within(issuePanel).getByLabelText(/테넌트 ID/i)).toBeInTheDocument();
    const keyList = screen.getByRole("region", { name: /등록된 키/ });
    expect(await within(keyList).findByText("vk_existing")).toBeInTheDocument();
    expect(within(keyList).getByText("25.0%")).toBeInTheDocument();
    await user.click(within(keyList).getByRole("button", { name: "수정" }));
    expect(within(keyList).getByLabelText("수정 RPM")).toBeInTheDocument();
    await user.click(within(keyList).getByRole("button", { name: "취소" }));
    expect(within(keyList).queryByLabelText("수정 RPM")).not.toBeInTheDocument();

    // 사용량: 조회 조건 영역 + 캐시 적중률 KPI
    await user.click(screen.getByRole("button", { name: /사용량/ }));
    expect(screen.getByRole("region", { name: /조회 조건/ })).toBeInTheDocument();
    expect(await screen.findByText("25.0%")).toBeInTheDocument();

    // 가상 모델: resourceVersion + 미저장 변경 표시
    await user.click(screen.getByRole("button", { name: /가상 모델/ }));
    expect(await screen.findByText(/rv-vm-1/)).toBeInTheDocument();
    expect(screen.queryByText(/저장되지 않은 변경/)).not.toBeInTheDocument();
    await user.type(screen.getByLabelText("가상 모델 이름 0"), "-v2");
    expect(screen.getByText(/저장되지 않은 변경/)).toBeInTheDocument();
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

  it("keeps profile start and capture disabled until confirm and warmup", async () => {
    mockDefaultApi();
    window.sessionStorage.setItem(SESSION_TOKEN_KEY, "adm_valid");
    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole("button", { name: "Profile" }));
    const start = await screen.findByRole("button", { name: "세션 시작" });
    expect(start).toBeDisabled();
    await user.type(screen.getByLabelText("모델명 확인"), "exaone");
    expect(start).toBeEnabled();
    await user.click(start);
    expect(await screen.findByTestId("profile-phase")).toHaveTextContent("Ready");
    expect(screen.getByRole("button", { name: "녹화" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "워밍업" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "녹화" })).toBeEnabled());
    await user.clear(screen.getByLabelText("측정 요청"));
    await user.click(screen.getByLabelText("측정 요청"));
    await user.paste('{"model":"exaone-3.5-32b","messages":[]}');
    await user.click(screen.getByRole("button", { name: "녹화" }));
    expect(await screen.findByRole("button", { name: /rbln_0.pb 다운로드/ })).toBeInTheDocument();
  });
});

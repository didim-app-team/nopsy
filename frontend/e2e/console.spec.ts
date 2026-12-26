import { expect, test } from "@playwright/test";

test("login -> immediate 30m chart -> issue key -> model delete confirmation -> live circuit SSE update", async ({
  page,
  request,
}) => {
  await page.goto("/");

  // 1. 로그인 (sessionStorage에만 저장)
  await page.getByPlaceholder("관리자 Bearer 토큰 입력").fill("e2e-admin-secret");
  await page.getByRole("button", { name: "접속" }).click();

  // 2. 진입 즉시 30분 시계열 차트가 표시된다.
  await expect(page.getByTestId("overview-rps-chart")).toBeVisible();
  const circleCount = await page.getByTestId("overview-rps-chart").locator("circle").count();
  expect(circleCount).toBe(30);

  const sessionTok = await page.evaluate(() => window.sessionStorage.getItem("nopsy_admin_token"));
  const localTok = await page.evaluate(() => window.localStorage.getItem("nopsy_admin_token"));
  expect(sessionTok).toBe("e2e-admin-secret");
  expect(localTok).toBeNull();

  // 3. 키 발급 -> 1회용 토큰 모달 -> 목록 반영
  await page.getByRole("button", { name: "키", exact: true }).click();
  await expect(page.getByText("vk_seed")).toBeVisible();
  await page.getByLabel("키 ID (선택)").fill("vk_e2e");
  await page.getByLabel("테넌트 ID").fill("ten_e2e");
  await page.getByRole("button", { name: "키 발급" }).click();

  const dialog = page.getByRole("dialog", { name: "발급된 토큰" });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByTestId("one-time-token")).toContainText("nopsy_vk_e2e_");
  await dialog.getByRole("button", { name: /확인했습니다/ }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByTestId("keys-table")).toContainText("vk_e2e");

  // Profile: 모델이 남아 있을 때 세션 시작 → 녹화 → 다운로드 → 종료
  await page.getByRole("button", { name: "Profile" }).click();
  await expect(page.getByRole("button", { name: "세션 시작" })).toBeDisabled();
  await page.getByLabel("모델명 확인").fill("exaone");
  await page.getByRole("button", { name: "세션 시작" }).click();
  await expect(page.getByTestId("profile-phase")).toContainText("Ready");
  await page.getByLabel("측정 요청").fill('{"model":"exaone-3.5-32b","messages":[{"role":"user","content":"측정"}]}');
  await page.getByRole("button", { name: "워밍업" }).click();
  await page.getByRole("button", { name: "녹화" }).click();
  const downloadBtn = page.getByRole("button", { name: /rbln_0.pb 다운로드/ });
  await expect(downloadBtn).toBeVisible();
  const downloadPromise = page.waitForEvent("download");
  await downloadBtn.click();
  const download = await downloadPromise;
  expect(download.suggestedFilename()).toBe("rbln_0.pb");
  await page.getByRole("button", { name: "세션 종료" }).click();
  await expect(page.getByTestId("profile-phase")).toHaveCount(0);

  // 4. 모델 화면 -> 확인 문구 미입력 시 삭제 버튼 비활성, 정확히 입력 후 삭제
  await page.getByRole("button", { name: "모델", exact: true }).click();
  const modelCard = page.getByTestId("model-card-exaone");
  await expect(modelCard).toBeVisible();
  const deleteBtn = modelCard.getByRole("button", { name: "모델 삭제" });
  await expect(deleteBtn).toBeDisabled();

  await modelCard.getByPlaceholder("exaone").fill("wrong");
  await expect(deleteBtn).toBeDisabled();
  await modelCard.getByPlaceholder("exaone").fill("exaone");
  await expect(deleteBtn).toBeEnabled();
  await deleteBtn.click();
  await expect(modelCard).toBeHidden();

  // 5. 모니터링 화면 -> 실시간 서킷 이벤트 수신 시 차트 마커·피드·NPU 엔드포인트 상태 즉시 갱신
  await page.getByRole("button", { name: "모니터링" }).click();
  await expect(page.getByTestId("npu-endpoints-table")).toContainText("HEALTHY");

  const trig = await request.post("/__test/circuit", {
    data: { endpoint_id: "ep-exaone-0", reason: "TDR_EVENT" },
  });
  expect(trig.ok()).toBeTruthy();

  await page.getByRole("button", { name: "모니터링" }).click();
  await expect(page.getByTestId("circuit-live-feed")).toContainText("TDR_EVENT");
  await expect(page.getByTestId("gateway-rps-chart").getByTestId("circuit-marker-1")).toBeVisible();
  await expect(page.getByTestId("npu-endpoints-table")).toContainText("CIRCUIT_OPEN");
});

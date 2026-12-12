import { expect, test, type Page } from "@playwright/test";

async function mount(page: Page) {
  await page.goto("/workspaces/create", { waitUntil: "load" });
  await expect(page.getByRole("button").first()).toBeVisible({
    timeout: 120_000,
  });
  await page.keyboard.press("Escape");
  await page.evaluate(async (path) => {
    (await import(/* @vite-ignore */ path)).mount();
  }, `/@fs${process.env.LVK_E2E_SOURCE_ROOT}/tests/server/fixtures/async-questions.tsx`);
  return page.getByRole("region", { name: "Async question regression" });
}

test("asynchronous questions keep drafts and submit answers by question ID", async ({
  page,
}) => {
  test.skip(
    !process.env.LVK_E2E_SOURCE_ROOT,
    "Requires the development Vite server",
  );
  const sent: Array<{
    request_id: string;
    question_id: string;
    answer: string;
    retry_unconfirmed: boolean;
  }> = [];
  let rejection = "Test delivery rejected";
  await page.route("**/api/sessions/a/questions/answer", async (route) => {
    expect(route.request().method()).toBe("POST");
    sent.push(route.request().postDataJSON());
    await route.fulfill(
      rejection
        ? { status: 409, json: { message: rejection } }
        : { json: { success: true, data: { accepted: true } } },
    );
  });
  let panel = await mount(page);
  await panel.getByRole("button", { name: /unanswered|未回答/ }).click();
  await panel.getByRole("button", { name: "Blue", exact: true }).click();
  expect(sent).toHaveLength(0); // Selection alone must never submit an answer.
  await expect(panel.getByLabel("Which colour?")).toHaveValue("Blue");
  await panel.getByLabel("Any constraints?").fill("Keep the existing layout");
  await panel.getByLabel("Normal message").fill("Unrelated draft");
  await panel.getByRole("button", { name: "Continue work" }).click();
  await expect(panel.getByLabel("Work progress")).toHaveText("1");
  await panel
    .getByRole("button", { name: /Send answer|回答を送信/ })
    .first()
    .click();
  await expect(panel.getByRole("alert")).toContainText(
    "Test delivery rejected",
  );
  await expect(panel.getByLabel("Which colour?")).toHaveValue("Blue");
  await expect(panel.getByLabel("Normal message")).toHaveValue(
    "Unrelated draft",
  );
  expect(sent[0]).toEqual({
    request_id: expect.stringMatching(/^[0-9a-f-]{36}$/),
    question_id: "test:test-message:0",
    answer: "Blue",
    retry_unconfirmed: false,
  });
  rejection = "";
  await panel
    .getByRole("button", { name: /Send answer|回答を送信/ })
    .first()
    .click();
  await expect(panel.getByLabel("Which colour?")).toHaveCount(0);
  await expect(panel.getByLabel("Any constraints?")).toHaveValue(
    "Keep the existing layout",
  );
  expect(sent).toHaveLength(2);
  expect(sent[1]).toEqual({ ...sent[0], request_id: expect.any(String) });
  expect(sent[1].request_id).not.toBe(sent[0].request_id);
  panel = await mount(page); // Reload: retain answered state and the remaining draft.
  await panel.getByRole("button", { name: /unanswered|未回答/ }).click();
  await expect(panel.getByLabel("Which colour?")).toHaveCount(0);
  await expect(panel.getByLabel("Any constraints?")).toHaveValue(
    "Keep the existing layout",
  );
  rejection = "Question has expired";
  await panel.getByRole("button", { name: /Send answer|回答を送信/ }).click();
  await expect(panel.getByRole("alert")).toContainText(rejection);
  await expect(panel.getByLabel("Any constraints?")).toHaveValue(
    "Keep the existing layout",
  );
  expect(sent).toHaveLength(3);
  expect(sent[2]).toMatchObject({
    question_id: "test:test-message:1",
    answer: "Keep the existing layout",
    retry_unconfirmed: false,
  });
  await panel.getByRole("button", { name: "Switch session" }).click();
  await panel.getByRole("button", { name: /unanswered|未回答/ }).click();
  await expect(panel.getByLabel("Which colour?")).toHaveValue("");
});

test("a delayed answer stays with its original session", async ({ page }) => {
  test.skip(
    !process.env.LVK_E2E_SOURCE_ROOT,
    "Requires the development Vite server",
  );
  let release!: () => void;
  const accepted = new Promise<void>((resolve) => {
    release = resolve;
  });
  let requests = 0;
  await page.route("**/api/sessions/a/questions/answer", async (route) => {
    expect(route.request().postDataJSON()).toMatchObject({
      question_id: "test:test-message:0",
      answer: "Blue",
    });
    requests += 1;
    await accepted;
    await route.fulfill({ json: { success: true, data: { accepted: true } } });
  });
  const panel = await mount(page);
  await panel.getByRole("button", { name: /unanswered|未回答/ }).click();
  await panel.getByRole("button", { name: "Blue", exact: true }).click();
  await panel
    .getByRole("button", { name: /Send answer|回答を送信/ })
    .first()
    .click();
  await expect.poll(() => requests).toBe(1);
  await expect(
    panel.getByRole("button", { name: /Sending|送信中/ }),
  ).toBeDisabled();
  await panel.getByRole("button", { name: "Switch session" }).click();
  await panel.getByRole("button", { name: /unanswered|未回答/ }).click();
  await panel.getByLabel("Which colour?").fill("Other session draft");
  release();
  await expect
    .poll(() =>
      page.evaluate(
        () =>
          JSON.parse(
            localStorage.getItem("lvk:async-questions:regression:a") ?? "{}",
          ).answered?.length,
      ),
    )
    .toBe(1);
  await expect(panel.getByLabel("Which colour?")).toHaveValue(
    "Other session draft",
  );
  await panel.getByRole("button", { name: "Switch session" }).click();
  await panel.getByRole("button", { name: /unanswered|未回答/ }).click();
  await expect(panel.getByLabel("Which colour?")).toHaveCount(0);
  expect(requests).toBe(1);
});

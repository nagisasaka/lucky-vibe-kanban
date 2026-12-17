import { expect, test, type Page, type Route } from "@playwright/test";
import type { PendingAgentQuestion } from "../../../shared/types";

const colour: PendingAgentQuestion = {
  session_id: "a",
  agent_run_id: "run",
  workspace_id: "workspace",
  id: "test:test-message:0",
  title: "Which colour?",
  options: ["Blue", "Green"],
  delivery_status: null,
  retry_of: null,
};
const constraints = {
  ...colour,
  id: "test:test-message:1",
  title: "Any constraints?",
  options: [],
};
const storageKey = "lvk:async-questions:regression:a";

async function mockQuestions(page: Page) {
  const sessions = { a: [colour, constraints] };
  const other = sessions.a.map((question) => ({
    ...question,
    session_id: "b",
  }));
  await page.route("**/api/sessions/*/questions", (route) => {
    const session = route.request().url().split("/").at(-2);
    return route.fulfill({
      json: { success: true, data: session === "a" ? sessions.a : other },
    });
  });
  return sessions;
}

async function mount(page: Page, notified?: string) {
  await page.goto("/workspaces/create", { waitUntil: "load" });
  await expect(page.getByRole("button").first()).toBeVisible({
    timeout: 120_000,
  });
  await page.keyboard.press("Escape");
  await page.evaluate(
    async ({ path, notified }) => {
      (await import(/* @vite-ignore */ path)).mount(notified);
    },
    {
      path: `/@fs${process.env.LVK_E2E_SOURCE_ROOT}/tests/server/fixtures/async-questions.tsx`,
      notified,
    },
  );
  return page.getByRole("region", { name: "Async question regression" });
}

test("asynchronous questions keep drafts and submit answers by question ID", async ({
  page,
}) => {
  test.skip(
    !process.env.LVK_E2E_SOURCE_ROOT,
    "Requires the development Vite server",
  );
  const sessions = await mockQuestions(page);
  const sent: Array<{
    request_id: string;
    question_id: string;
    answer: string;
    retry_of: string | null;
  }> = [];
  let rejection = "Test delivery rejected";
  await page.route("**/api/sessions/a/questions/answer", async (route) => {
    expect(route.request().method()).toBe("POST");
    sent.push(route.request().postDataJSON());
    if (!rejection) sessions.a = [constraints];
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
    retry_of: null,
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
  panel = await mount(page); // Reload the Server list and the remaining draft.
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
    retry_of: null,
  });
  await panel.getByRole("button", { name: "Switch session" }).click();
  await panel.getByRole("button", { name: /unanswered|未回答/ }).click();
  await expect(panel.getByLabel("Which colour?")).toHaveValue("");
});

test("a late poll cannot restore an answer delivered while its session is hidden", async ({
  page,
}) => {
  test.skip(
    !process.env.LVK_E2E_SOURCE_ROOT,
    "Requires the development Vite server",
  );
  const sessions = await mockQuestions(page);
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
    sessions.a = [constraints];
    await route.fulfill({ json: { success: true, data: { accepted: true } } });
  });
  const panel = await mount(page);
  await panel.getByRole("button", { name: /unanswered|未回答/ }).click();
  await panel.getByRole("button", { name: "Blue", exact: true }).click();

  // Hold the periodic GET with the list from before the answer.
  const list = "**/api/sessions/a/questions";
  let capture!: (route: Route) => void;
  const nextPoll = new Promise<Route>((resolve) => {
    capture = resolve;
  });
  await page.route(list, capture, { times: 1 });
  const poll = await nextPoll;
  const beforeAnswer = sessions.a;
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
        (key) => JSON.parse(localStorage.getItem(key) ?? "{}"),
        storageKey,
      ),
    )
    .toEqual({ drafts: {} });

  await poll.fulfill({ json: { success: true, data: beforeAnswer } });
  await (await poll.request().response())!.finished();
  await expect(panel.getByLabel("Which colour?")).toHaveValue(
    "Other session draft",
  );

  // A failed refresh must leave only the other question in A's cache.
  await page.route(list, (route) => route.fulfill({ status: 503 }));
  const refresh = page.waitForResponse(list);
  await panel.getByRole("button", { name: "Switch session" }).click();
  expect((await refresh).status()).toBe(503);
  await panel.getByRole("button", { name: /unanswered|未回答/ }).click();
  await expect(panel.getByLabel("Any constraints?")).toBeVisible();
  await expect(panel.getByLabel("Which colour?")).toHaveCount(0);
  await expect(
    panel.getByRole("button", { name: "Blue", exact: true }),
  ).toHaveCount(0);
  await expect(
    panel.getByRole("button", { name: /Send answer|回答を送信/ }),
  ).toHaveCount(1);
  expect(requests).toBe(1);
});

test("old answered IDs cannot hide a pending or retryable question on notification return", async ({
  page,
}) => {
  test.skip(
    !process.env.LVK_E2E_SOURCE_ROOT,
    "Requires the development Vite server",
  );
  const sessions = await mockQuestions(page);
  const previous = "9dfbf43d-2376-499a-b0f2-7c3d414a3431";
  await page.addInitScript(
    ({ key, id }) => {
      if (localStorage.getItem(key)) return;
      localStorage.setItem(
        key,
        JSON.stringify({ drafts: { [id]: "Blue" }, answered: [id] }),
      );
    },
    { key: storageKey, id: colour.id },
  );
  const sent: unknown[] = [];
  await page.route("**/api/sessions/a/questions/answer", async (route) => {
    sent.push(route.request().postDataJSON());
    // A confirmed POST should still close its question if the refresh fails.
    await page.route(
      "**/api/sessions/a/questions",
      (refresh) => refresh.fulfill({ status: 503 }),
      { times: 1 },
    );
    sessions.a = [constraints];
    await route.fulfill({ json: { success: true, data: { accepted: true } } });
  });
  let panel = await mount(page, colour.id);
  await expect(panel.getByLabel("Which colour?")).toHaveValue("Blue");
  await expect(
    panel.getByRole("button", { name: /Send answer|回答を送信/ }).first(),
  ).toBeEnabled();

  sessions.a = [
    { ...colour, delivery_status: "in_progress", retry_of: previous },
  ];
  panel = await mount(page, colour.id);
  await expect(panel.locator('p[role="status"]')).toContainText(
    /Sending|送信中/,
  );
  await expect(
    panel.getByRole("button", { name: /Retry the same answer|同じ回答を再送/ }),
  ).toBeDisabled();

  sessions.a = [
    constraints,
    { ...colour, delivery_status: "unconfirmed", retry_of: previous },
  ];
  panel = await mount(page, colour.id);
  await expect(panel.getByRole("textbox").nth(1)).toHaveAccessibleName(
    "Which colour?",
  );
  await expect(panel.getByLabel("Which colour?")).toHaveValue("Blue");
  await expect(panel.locator('p[role="status"]')).toContainText(
    /deliver it twice|重複して届く可能性/,
  );
  expect(sent).toHaveLength(0);
  const refresh = page.waitForResponse(
    (response) =>
      response.url().endsWith("/api/sessions/a/questions") &&
      response.status() === 503,
  );
  await panel
    .getByRole("button", { name: /Retry the same answer|同じ回答を再送/ })
    .click();
  await refresh;
  await expect(panel.getByLabel("Which colour?")).toHaveCount(0);
  expect(sent).toEqual([
    {
      question_id: colour.id,
      answer: "Blue",
      retry_of: previous,
      request_id: expect.any(String),
    },
  ]);

  // A later poll can report the same ID as pending again, even before reload.
  sessions.a = [
    { ...colour, delivery_status: "undelivered", retry_of: previous },
  ];
  await expect(panel.locator('p[role="status"]')).toContainText(
    /stopped before delivery|未配送/,
  );
  await expect(panel.getByLabel("Which colour?")).toHaveValue("");
  await panel.getByLabel("Which colour?").fill("Blue");
  await expect(
    panel.getByRole("button", { name: /Retry the same answer|同じ回答を再送/ }),
  ).toBeEnabled();
  expect(sent).toHaveLength(1);
});

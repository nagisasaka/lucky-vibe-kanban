import { test, expect, type APIRequestContext } from "@playwright/test";
import { randomUUID } from "node:crypto";
import { mkdirSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

async function configureFixture(request: APIRequestContext) {
  const access = await (await request.get("/api/access/status")).json();
  const headers = {
    "x-lvk-csrf": access.csrf,
    Origin: process.env.LVK_E2E_BASE_URL!,
  };
  const api = async (
    url: string,
    data?: unknown,
    method = data === undefined ? "GET" : "POST",
  ) => {
    const response = await request.fetch(url, { method, data, headers });
    const body = await response.json();
    expect(response.ok(), JSON.stringify(body)).toBeTruthy();
    expect(body.success, JSON.stringify(body)).toBeTruthy();
    return body.data;
  };
  const info = await api("/api/info");
  await api(
    "/api/config",
    {
      ...info.config,
      disclaimer_acknowledged: true,
      onboarding_acknowledged: true,
      analytics_enabled: false,
      show_release_notes: false,
      language: "EN",
      showcases: { seen_features: ["workspaces-guide"] },
    },
    "PUT",
  );
  return api;
}

test("real UI/SQLite preserves REVIEW through reload and executes a bounded normal turn", async ({
  page,
  request,
}, testInfo) => {
  const api = await configureFixture(request);
  const directory = join(process.env.LVK_REVIEW_TEST_ROOT!, randomUUID());
  mkdirSync(directory);
  const created = await api("/api/workspaces/start", {
    mode: "direct_folder",
    name: "REVIEW browser fixture",
    repos: [],
    directory_path: directory,
    linked_issue: null,
    attachment_ids: [],
    executor_config: {
      executor: "CODEX",
      execution_mode: "code",
      permission_policy: "SUPERVISED",
    },
    prompt: "Initial CODE fixture",
  });
  const initial = created.agent_run.agent_run_id;
  const session = created.agent_run.state.session_id;
  await expect
    .poll(async () => (await api(`/api/agent-runs/${initial}`)).status)
    .toBe("succeeded");
  await page.goto(`/workspaces/${created.workspace.id}`);
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Code", exact: true }).click();
  await page.getByRole("menuitem", { name: "Review", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Review", exact: true }),
  ).toBeVisible();
  await expect
    .poll(async () => JSON.stringify(await api("/api/scratch")))
    .toContain('"execution_mode":"review"');
  await page.reload();
  await expect(
    page.getByRole("button", { name: "Review", exact: true }),
  ).toBeVisible();
  const editor = page.getByRole("textbox", { name: "Markdown editor" });
  await editor.fill(
    "Review this fixture; investigate only, report findings and stop.",
  );
  const sent = page.waitForResponse(
    (response) =>
      response.url().includes("/follow-up") &&
      response.request().method() === "POST",
  );
  await editor.press("Enter");
  const response = await sent;
  expect(response.ok(), await response.text()).toBeTruthy();
  expect(response.request().postDataJSON().executor_config.execution_mode).toBe(
    "review",
  );
  const run = (await response.json()).data.agent_run_id;
  await expect
    .poll(async () => (await api(`/api/agent-runs/${run}`)).status)
    .toBe("succeeded");
  const saved = await api(`/api/sessions/${session}/executor-config`);
  expect(saved.execution_mode).toBe("review");
  expect(saved.permission_policy).toBe("SUPERVISED");
  const state = await api(`/api/agent-runs/${run}`);
  expect(state.terminal_output.content).toContain("REVIEW fixture findings");
  await page.reload();
  await expect(
    page.getByRole("button", { name: "Review", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByText("REVIEW fixture findings: report and stop.", {
      exact: true,
    }),
  ).toBeVisible();
  await page.screenshot({
    path: testInfo.outputPath("review-result.png"),
    fullPage: true,
  });
  const traces = readdirSync(process.env.LVK_REVIEW_FIXTURE_TRACE!).flatMap(
    (name) =>
      readFileSync(join(process.env.LVK_REVIEW_FIXTURE_TRACE!, name), "utf8")
        .trim()
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line)),
  );
  const starts = traces.filter((value) =>
    ["thread/start", "thread/resume"].includes(value.method),
  );
  expect(starts.some((value) => value.review)).toBeTruthy();
  const codeStart = starts.find((value) => !value.review);
  expect(codeStart?.approval).toBeTruthy();
  expect(
    starts
      .filter((value) => value.review)
      .every((value) => value.approval === codeStart.approval),
  ).toBeTruthy();
  expect(
    starts
      .filter((value) => value.review)
      .every((value) => value.sandbox === "workspace-write"),
  ).toBeTruthy();
  expect(traces.filter((value) => value.method === "turn/start")).toHaveLength(
    2,
  );
  expect(
    traces.filter((value) => value.method.startsWith("thread/goal/")),
  ).toHaveLength(0);
  expect(
    traces
      .filter((value) => value.method === "turn/start")
      .every((value) => value.collaboration_mode === "default"),
  ).toBeTruthy();
});

test("browser steers the current Codex Run after a Goal completes in the same Session", async ({
  page,
  request,
}) => {
  const api = await configureFixture(request);
  const directory = join(process.env.LVK_REVIEW_TEST_ROOT!, randomUUID());
  mkdirSync(directory);
  const config = { executor: "CODEX", permission_policy: "SUPERVISED" };
  const created = await api("/api/workspaces/start", {
    mode: "direct_folder",
    name: "Steering browser fixture",
    repos: [],
    directory_path: directory,
    linked_issue: null,
    attachment_ids: [],
    executor_config: { ...config, execution_mode: "code" },
    prompt: "Hold CODE for steering: regular Run",
  });
  const session = created.agent_run.state.session_id;
  const initial = created.agent_run.agent_run_id;
  const state = (id: string) => api(`/api/agent-runs/${id}`);
  const followUp = async (prompt: string, goal = false) =>
    (
      await api(`/api/sessions/${session}/follow-up`, {
        prompt,
        executor_config: goal ? { ...config, execution_mode: "goal" } : config,
      })
    ).agent_run_id;
  const waitForRun = (id: string, status: string, goalStatus?: string) =>
    expect
      .poll(async () => {
        const run = await state(id);
        return [run.status, run.projection_status, run.goal?.status];
      })
      .toEqual([status, "current", goalStatus]);

  await page.goto(`/workspaces/${created.workspace.id}`);
  await page.keyboard.press("Escape");
  const editor = page.getByRole("textbox", { name: "Markdown editor" });
  const steer = page.getByRole("button", { name: "Steer", exact: true });
  const queue = page.getByRole("button", { name: /^Queue\b/ });
  const queuePath = `/api/sessions/${session}/queue`;
  const submitSteering = async (id: string, content: string) => {
    await editor.fill(content);
    await expect(steer).toBeEnabled();
    const sent = page.waitForResponse(
      (response) =>
        response.request().method() === "POST" &&
        new URL(response.url()).pathname.endsWith("/steer"),
    );
    await steer.click();
    const response = await sent;
    expect(new URL(response.url()).pathname).toBe(
      `/api/agent-runs/${id}/steer`,
    );
    expect(response.request().postDataJSON().content).toBe(content);
    return response;
  };
  const steerAndFinish = async (
    id: string,
    content: string,
    goalStatus?: string,
  ) => {
    const response = await submitSteering(id, content);
    expect(response.ok(), await response.text()).toBeTruthy();
    await waitForRun(id, "succeeded", goalStatus);
    expect((await state(id)).terminal_output.content).toBe(
      `Fixture steered: ${content}`,
    );
    await expect(steer).toHaveCount(0);
  };

  await waitForRun(initial, "running");
  await steerAndFinish(initial, "STEER_REGULAR_CODE");

  const goal = await followUp("Steering fixture goal", true);
  await waitForRun(goal, "running", "active");
  await expect(steer).toBeVisible();
  await page.getByRole("button", { name: "Pause", exact: true }).click();
  await waitForRun(goal, "running", "paused");
  await editor.fill("EXPLICIT_QUEUE_WHILE_PAUSED");
  await expect(steer).toHaveCount(0);
  expect((await api(queuePath)).status).toBe("empty");
  await queue.click();
  await expect(
    page.getByRole("region", { name: "Follow-up queue" }),
  ).toContainText("EXPLICIT_QUEUE_WHILE_PAUSED");
  expect((await api(queuePath)).messages).toHaveLength(1);
  await api(queuePath, undefined, "DELETE");
  await page.getByRole("button", { name: "Resume", exact: true }).click();
  await waitForRun(goal, "running", "active");
  await steerAndFinish(goal, "STEER_ACTIVE_GOAL", "complete");

  const code = await followUp("Hold CODE for steering: after Goal completion");
  await waitForRun(code, "running", "complete");
  expect((await state(code)).session_id).toBe(session);
  expect((await state(code)).provider_session.provider_session_id).toBe(
    (await state(goal)).provider_session.provider_session_id,
  );
  expect(
    (await api(`/api/agent-runs/session/${session}`)).find(
      (run: { agent_run_id: string }) => run.agent_run_id === code,
    ).execution_mode,
  ).toBe("code");
  await expect(queue).toBeVisible();
  const rejected = await submitSteering(code, "STEERING_REJECTED");
  expect(rejected.ok()).toBeFalsy();
  await expect(
    page.getByText(/Delivery of the instruction could not be confirmed/),
  ).toBeVisible();
  await expect(editor).toHaveText("STEERING_REJECTED");
  expect((await api(queuePath)).status).toBe("empty");
  await steerAndFinish(code, "STEER_CODE_AFTER_GOAL", "complete");
  expect((await state(goal)).goal.status).toBe("complete");
});

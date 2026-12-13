import { test, expect, type APIRequestContext } from "@playwright/test";
import { execFileSync, spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import type { AgentRunHistoryPage } from "../../shared/types";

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
      executor_profile: { executor: "CODEX", variant: null },
      disclaimer_acknowledged: true,
      onboarding_acknowledged: true,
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
  const instructions = page.getByTestId("lvk-instructions");
  await expect(instructions).toHaveCount(2);
  const review = instructions.last();
  const title = review.locator("summary");
  await expect(title).toHaveText("LVK system instructions");
  await expect(review.locator("pre")).toBeHidden();
  await title.click();
  const body = review.locator("pre");
  await expect(body).toBeVisible();
  expect(
    (await body.innerText()).match(/execution mode is REVIEW/g),
  ).toHaveLength(1);
  expect(await body.innerText()).not.toContain("thread/inject_items");
  await title.click();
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

test("TODO Issue starts and queues REVIEW from the board and standalone Workspace", async ({
  page,
  request,
}) => {
  const api = await configureFixture(request);
  const access = await (await request.get("/api/access/status")).json();
  const headers = {
    "x-lvk-csrf": access.csrf,
    Origin: process.env.LVK_E2E_BASE_URL!,
  };
  const board = async (path: string, data?: unknown) => {
    const response = await request.fetch(`/api/local/v1${path}`, {
      method: data === undefined ? "GET" : "POST",
      data,
      headers,
    });
    expect(response.ok(), await response.text()).toBeTruthy();
    return response.json();
  };
  const { data: project } = await board("/projects", {
    key: "TODO664",
    name: "TODO REVIEW fixture",
    color: "#008855",
  });
  const { project_statuses: statuses } = await board(
    `/fallback/project_statuses?project_id=${project.id}`,
  );
  const todo = statuses.find(
    (status: { kind: string }) => status.kind === "todo",
  );
  const inProgress = statuses.find(
    (status: { kind: string }) => status.kind === "in_progress",
  );
  const { data: issue } = await board("/issues", {
    project_id: project.id,
    status_id: todo.id,
    title: "Investigate a TODO Issue",
    description: "Review the fixture and report.",
    extension_metadata: {},
  });
  const source = join(process.env.LVK_REVIEW_TEST_ROOT!, randomUUID());
  mkdirSync(source);
  execFileSync("git", ["-C", source, "init", "-b", "main"]);
  execFileSync("git", [
    "-C",
    source,
    "-c",
    "user.name=Fixture",
    "-c",
    "user.email=fixture@example.invalid",
    "commit",
    "--allow-empty",
    "-m",
    "initial",
  ]);
  const repo = await api("/api/repos", { path: source });
  await api(
    `/api/scratch/PROJECT_REPO_DEFAULTS/${project.id}`,
    {
      payload: {
        type: "PROJECT_REPO_DEFAULTS",
        data: { repos: [{ repo_id: repo.id, target_branch: "main" }] },
      },
    },
    "PUT",
  );
  const postRequest = (path: string) =>
    page.waitForResponse(
      (response) =>
        response.request().method() === "POST" &&
        new URL(response.url()).pathname === path,
    );
  const expectColumn = async (statusId: string) => {
    await expect
      .poll(async () => {
        const { issues } = await board(
          `/fallback/issues?project_id=${project.id}&scope=selected&selected_issue_id=${issue.id}`,
        );
        return issues.map(
          (item: { status_id: string; review_only: boolean }) => [
            item.status_id,
            item.review_only,
          ],
        );
      })
      .toEqual([[statusId, true]]);
  };

  page.on("pageerror", (error) => console.error(error.message));
  await page.goto(`/projects/${project.id}/issues/${issue.id}`);
  const startWork = page.getByRole("button", {
    name: /^New single-agent attempt/,
  });
  await expect(startWork).toBeVisible({ timeout: 60_000 });
  await startWork.click();
  const target = page.getByRole("button", {
    name: "Use this workspace",
    exact: true,
  });
  await target.click();
  await page.waitForURL(`**/issues/${issue.id}/workspaces/create/*`);
  await target.click();
  const mode = page.getByRole("button", { name: "Review", exact: true });
  await mode.click();
  await expect(page.getByRole("menuitem")).toHaveCount(1);
  await page.keyboard.press("Escape");
  const started = postRequest("/api/workspaces/start");
  await page.getByRole("button", { name: "Create", exact: true }).click();
  const response = await started;
  expect(response.request().postDataJSON().executor_config.execution_mode).toBe(
    "review",
  );
  expect(response.ok(), await response.text()).toBeTruthy();
  const { data: created } = await response.json();
  const runId = created.agent_run.agent_run_id;
  await expect
    .poll(async () => (await api(`/api/agent-runs/${runId}`)).status)
    .toBe("succeeded");
  await expectColumn(todo.id);

  const session = created.agent_run.state.session_id;
  await page.goto(`/workspaces/${created.workspace.id}`);
  await expect(mode).toBeVisible();
  const editor = page.getByRole("textbox", { name: "Markdown editor" });
  await editor.fill("Hold CODE for steering: TODO review");
  const sent = postRequest(`/api/sessions/${session}/follow-up`);
  await editor.press("Enter");
  const followUp = await sent;
  expect(followUp.ok(), await followUp.text()).toBeTruthy();
  expect(followUp.request().postDataJSON().executor_config.execution_mode).toBe(
    "review",
  );
  await expectColumn(inProgress.id);

  const queuePath = `/api/sessions/${session}/queue`;
  const rejected = await request.post(queuePath, {
    headers,
    data: {
      message: "Reject explicit CODE while REVIEW is running",
      executor_config: { executor: "CODEX", execution_mode: "code" },
    },
  });
  expect(rejected.status()).toBe(400);
  expect(await rejected.text()).toContain("only REVIEW Runs");

  await editor.fill("Queued REVIEW fixture");
  const queued = postRequest(queuePath);
  await page.getByRole("button", { name: /^Queue\b/ }).click();
  const queueResponse = await queued;
  expect(queueResponse.ok(), await queueResponse.text()).toBeTruthy();
  expect(
    queueResponse.request().postDataJSON().executor_config.execution_mode,
  ).toBe("review");
  await editor.fill("Finish the held REVIEW");
  await page.getByRole("button", { name: "Steer", exact: true }).click();
  await expect
    .poll(async () => {
      const runs = await api(`/api/agent-runs/session/${session}`);
      return Promise.all(
        runs.map(async (run: { agent_run_id: string; execution_mode: string }) => [
          (await api(`/api/agent-runs/${run.agent_run_id}`)).status,
          run.execution_mode,
        ]),
      );
    })
    .toEqual([
      ["succeeded", "review"],
      ["succeeded", "review"],
      ["succeeded", "review"],
    ]);
  await expectColumn(todo.id);
});

async function preparePushFixture(request: APIRequestContext, key: string, mask: number) {
  const api = await configureFixture(request);
  const access = await (await request.get("/api/access/status")).json();
  const board = async (path: string, data?: unknown) => {
    const response = await request.fetch(`/api/local/v1${path}`, {
      method: data === undefined ? "GET" : "POST",
      headers: {
        "x-lvk-csrf": access.csrf,
        Origin: process.env.LVK_E2E_BASE_URL!,
      },
      data,
    });
    const body = await response.text();
    expect(response.ok(), body).toBeTruthy();
    return JSON.parse(body);
  };
  const { data: project } = await board("/projects", {
    key,
    name: "PLAN Push fixture",
    color: "#008855",
  });
  const { project_statuses: statuses } = await board(
    `/fallback/project_statuses?project_id=${project.id}`,
  );
  const { data: issue } = await board("/issues", {
    project_id: project.id,
    status_id: statuses.find((status: { name: string }) => status.name === "Ready").id,
    title: "Verify the PLAN question",
    description: "",
    sort_order: 0,
    extension_metadata: {},
  });
  const notifications = await request.get("/api/web-push");
  expect(notifications.ok()).toBeTruthy();
  // The runner uses a local instance with no VAPID subject. Capture the
  // committed outbox and open its link without contacting a Push service.
  expect((await notifications.json()).public_key).toBeNull();
  function withFixtureDb<T>(action: (database: DatabaseSync) => T): T {
    const database = new DatabaseSync(
      join(process.env.LVK_INSTANCE_DIR!, "data", "db.v2.sqlite"),
      { timeout: 5000 },
    );
    try {
      return action(database);
    } finally {
      database.close();
    }
  }
  const blob = (id: string) => Buffer.from(id.replaceAll("-", ""), "hex");
  withFixtureDb((database) =>
    database.prepare(
      "INSERT INTO web_push_subscriptions(id,owner,project_id,endpoint_hash,sealed,event_mask) VALUES(?,?,?,?,X'00',?)",
    ).run(blob(randomUUID()), blob(randomUUID()), blob(project.id), key, mask),
  );
  const directory = join(process.env.LVK_REVIEW_TEST_ROOT!, randomUUID());
  mkdirSync(directory);
  execFileSync("git", ["init", "--quiet", "-b", "main", directory]);
  writeFileSync(join(directory, "source.txt"), "tracked fixture\n");
  execFileSync("git", ["-C", directory, "add", "source.txt"]);
  execFileSync("git", ["-C", directory, "-c", "user.name=Fixture", "-c",
    "user.email=fixture@example.invalid", "commit", "--quiet", "-m", "initial"]);
  const repo = await api("/api/repos", { path: directory });
  await api(`/api/scratch/PROJECT_REPO_DEFAULTS/${project.id}`, {
    payload: {
      type: "PROJECT_REPO_DEFAULTS",
      data: { repos: [{ repo_id: repo.id, target_branch: "main" }] },
    },
  }, "PUT");
  return { api, project, issue, repo, withFixtureDb, blob };
}

test("PLAN answers in the same Run and keeps the finished plan in browser history", async ({
  page,
  request,
}) => {
  const traceDir = process.env.LVK_REVIEW_FIXTURE_TRACE!;
  const previousTraces = new Set(readdirSync(traceDir));
  const turnModes = () => readdirSync(traceDir)
    .filter((name) => !previousTraces.has(name))
    .flatMap((name) => readFileSync(join(traceDir, name), "utf8").trim().split("\n"))
    .filter(Boolean)
    .map((line) => JSON.parse(line))
    .filter((event) => event.method === "turn/start")
    .map((event) => event.collaboration_mode);
  const { api, project, issue, repo, withFixtureDb, blob } =
    await preparePushFixture(request, "PLANPUSH", 67);
  const created = await api("/api/workspaces/start", {
    mode: "worktree",
    name: "PLAN browser fixture",
    repos: [{ repo_id: repo.id, target_branch: "main" }],
    linked_issue: { issue_id: issue.id, remote_project_id: project.id },
    executor_config: { executor: "CODEX", execution_mode: "plan", permission_policy: "SUPERVISED" },
    prompt: "Ask a question during PLAN",
  });
  const run = created.agent_run.agent_run_id;
  const session = created.agent_run.state.session_id;
  const state = () => api(`/api/agent-runs/${run}`);
  const runs = () => api(`/api/agent-runs/session/${session}`);
  await expect.poll(async () => (await state()).status).toBe("awaiting_input");
  const questionJobs = () => withFixtureDb((database) => database.prepare(
    `SELECT d.kind,d.reference_id,e.event_envelope
      FROM web_push_deliveries d
      JOIN agent_events e ON e.agent_run_id=d.agent_run_id AND e.run_attempt_id=d.attempt_id
        AND json_extract(e.event_envelope,'$.payload.type')='input_requested'
        AND json_extract(e.event_envelope,'$.payload.data.input_id')=d.reference_id
      WHERE d.agent_run_id=?`,
  ).all(blob(run)));
  await expect.poll(() => questionJobs().length).toBe(1);
  const [delivery] = questionJobs();
  const envelope = JSON.parse(delivery.event_envelope as string);
  expect(delivery.kind).toBe("input_requested");
  expect(envelope.payload.data.provider_metadata.method).toBe("item/tool/requestUserInput");
  expect(envelope.payload.data.provider_metadata.params.isBlocking).toBe(true);
  const pushSearch = new URLSearchParams({
    session_id: session,
    agent_run_id: run,
    push_target: `input:${envelope.run_attempt_id}:${delivery.reference_id}`,
  });
  await page.goto(`/projects/${project.id}/issues/${issue.id}/workspaces/${created.workspace.id}?${pushSearch}`);
  await page.keyboard.press("Escape");
  await expect(page.getByText("Which evidence should the plan use?").first()).toBeVisible();
  await page.getByRole("button", { name: /Review history/ }).click();
  await expect.poll(async () => (await state()).status).toBe("succeeded");
  expect(questionJobs()).toHaveLength(1);
  await page.reload();
  await expect(page.getByText("Fixture plan after the answer.", { exact: true })).toBeVisible();
  expect(await runs()).toHaveLength(1);
  expect(turnModes()).toEqual(["plan"]);
  expect((await runs())[0].execution_mode).toBe("plan");
  const workspaceRoot: string = created.workspace.container_ref;
  const checkout = [workspaceRoot, ...readdirSync(workspaceRoot).map((name) => join(workspaceRoot, name))]
    .find((path) => existsSync(join(path, "source.txt")));
  expect(checkout).toBeTruthy();
  expect(execFileSync("git", ["-C", checkout!, "diff", "HEAD", "--exit-code"], {encoding: "utf8"})).toBe("");
  expect(readFileSync(join(checkout!, "source.txt"), "utf8")).toBe("tracked fixture\n");

  await page.getByRole("button", { name: "Plan", exact: true }).click();
  await page.getByRole("menuitem", { name: "Code", exact: true }).click();
  const editor = page.getByRole("textbox", { name: "Markdown editor" });
  await editor.fill("Ask a nonblocking question and wait");
  const sent = page.waitForResponse((response) => response.url().endsWith("/follow-up") && response.request().method() === "POST");
  await editor.press("Enter");
  const response = await sent;
  expect(response.ok(), await response.text()).toBeTruthy();
  expect(response.request().postDataJSON().executor_config.execution_mode).toBe("code");
  const followUp = (await response.json()).data.agent_run_id;
  const followUpState = () => api(`/api/agent-runs/${followUp}`);
  const batchJobs = () => withFixtureDb((database) => database.prepare(
    "SELECT reference_id, lower(hex(attempt_id)) AS attempt FROM web_push_deliveries WHERE agent_run_id=? AND kind='async_questions' ORDER BY id",
  ).all(blob(followUp)));
  await expect.poll(() => batchJobs().length).toBe(2);
  const [questionPush, otherPush] = batchJobs();
  expect((await followUpState()).status).toBe("running");
  expect(await runs()).toHaveLength(2);
  expect(turnModes().sort()).toEqual(["default", "plan"]);
  const attempt = String(questionPush.attempt).replace(
    /^(.{8})(.{4})(.{4})(.{4})(.{12})$/, "$1-$2-$3-$4-$5",
  );
  const openBatch = (reference: unknown) => {
    const query = new URLSearchParams({
      session_id: session,
      agent_run_id: followUp,
      push_target: `async:${attempt}:${reference}`,
    });
    return page.goto(`/projects/${project.id}/issues/${issue.id}/workspaces/${created.workspace.id}?${query}`);
  };
  await openBatch(questionPush.reference_id);
  const portQuestions = page.getByRole("textbox", { name: "Which port should we use?" });
  await expect(portQuestions).toHaveCount(3);
  const questionId = `${attempt}:${questionPush.reference_id}:0`;
  await api(`/api/sessions/${session}/questions/answer`, {
    request_id: randomUUID(),
    question_id: questionId,
    answer: "8443",
  });
  await expect.poll(async () =>
    (await api(`/api/sessions/${session}/questions`)).map((question: { id: string }) => question.id).sort()
  ).toEqual([
    `${attempt}:${questionPush.reference_id}:1`,
    `${attempt}:${otherPush.reference_id}:0`,
  ].sort());
  const answerLogged = () => withFixtureDb((database) => database.prepare(
    "SELECT count(*) AS count FROM agent_events WHERE agent_run_id=? AND json_extract(event_envelope,'$.payload.data.message.role')='user' AND instr(json_extract(event_envelope,'$.payload.data.message.content'),?)>0",
  ).get(blob(followUp), `LVK question: ${questionId}`)?.count);
  await expect.poll(answerLogged).toBeGreaterThan(0);
  await page.reload();
  await expect(portQuestions).toHaveCount(2);
  await openBatch(otherPush.reference_id);
  await expect(portQuestions).toHaveCount(2);
  await expect(page.getByText("The question or approval from this notification is no longer waiting.")).toHaveCount(0);
  const command = randomUUID();
  await api(`/api/agent-runs/${followUp}/steer`, {
    command_id: command,
    idempotency_key: command,
    correlation_id: randomUUID(),
    created_at: new Date().toISOString(),
    content: "Finish fixture.",
  });
  await expect.poll(async () => (await followUpState()).status).toBe("succeeded");
  await page.reload();
  await expect(page.getByText("The question or approval from this notification is no longer waiting.")).toBeVisible();
  await expect(page.getByRole("textbox", { name: "Which port should we use?" })).toHaveCount(0);
  expect(await api(`/api/sessions/${session}/questions`)).toEqual([]);
  expect(await runs()).toHaveLength(2);

  const overlap = await api(`/api/sessions/${session}/follow-up`, {
    prompt: "Ask while approval is pending",
    executor_config: { executor: "CODEX", execution_mode: "code", permission_policy: "SUPERVISED" },
  });
  const overlapId = overlap.agent_run_id;
  const overlapState = () => api(`/api/agent-runs/${overlapId}`);
  await expect.poll(async () => {
    const state = await overlapState();
    if (state.status === "failed") throw new Error(JSON.stringify(state.last_error));
    return state.status;
  }).toBe("awaiting_approval");
  const overlapJobs = () => withFixtureDb((database) => database.prepare(
    "SELECT kind,reference_id FROM web_push_deliveries WHERE agent_run_id=? ORDER BY kind",
  ).all(blob(overlapId)));
  await expect.poll(() => overlapJobs().map((job) => job.kind)).toEqual([
    "approval_requested", "async_input_requested",
  ]);
  const [approvalJob, questionJob] = overlapJobs();
  const overlapAttempt = (await overlapState()).last_run_attempt_id;
  const openControl = (kind: string, referenceId: string) => {
    const query = new URLSearchParams({
      session_id: session,
      agent_run_id: overlapId,
      push_target: `${kind}:${overlapAttempt}:${referenceId}`,
    });
    return page.goto(`/projects/${project.id}/issues/${issue.id}/workspaces/${created.workspace.id}?${query}`);
  };
  await openControl("input", String(questionJob.reference_id));
  const answer = page.getByRole("button", { name: /Use the board/ });
  await expect(answer).toBeEnabled();
  await answer.click();
  const answered = () => withFixtureDb((database) => database.prepare(
    "SELECT count(*) AS count FROM agent_events WHERE agent_run_id=? AND json_extract(event_envelope,'$.payload.type')='input_resolved' AND json_extract(event_envelope,'$.payload.data.input_id')=?",
  ).get(blob(overlapId), String(questionJob.reference_id))?.count);
  await expect.poll(answered).toBeGreaterThan(0);
  expect((await overlapState()).status).toBe("awaiting_approval");
  expect(overlapJobs()).toHaveLength(2);
  await openControl("input", String(questionJob.reference_id));
  await expect(page.getByText("The question or approval from this notification is no longer waiting.")).toBeVisible();
  await openControl("approval", String(approvalJob.reference_id));
  const approve = page.getByRole("button", { name: /^Approve$/ }).last();
  await expect(approve).toBeEnabled();
  await approve.click();
  await expect.poll(async () => (await overlapState()).status).toBe("succeeded");
  await openControl("approval", String(approvalJob.reference_id));
  await expect(page.getByText("The question or approval from this notification is no longer waiting.")).toBeVisible();
  expect(await runs()).toHaveLength(3);
});

test("Outbox registration failure preserves Run startup, both question answers and completion", async ({
  page,
  request,
}) => {
  const { api, project, issue, repo, withFixtureDb, blob } =
    await preparePushFixture(request, "PUSHFAIL", 127);
  withFixtureDb((database) => database.exec(
    "CREATE TRIGGER test_block_push_registration BEFORE INSERT ON web_push_deliveries BEGIN SELECT RAISE(ABORT,'test Outbox registration unavailable'); END",
  ));
  let planId: string;
  let asyncId: string;
  const jobs = (id: string) => withFixtureDb((database) => database.prepare(
    "SELECT kind,reference_id FROM web_push_deliveries WHERE agent_run_id=? ORDER BY kind,reference_id",
  ).all(blob(id)));
  const starts = (id: string) => withFixtureDb((database) => database.prepare(
    `SELECT count(*) AS count FROM agent_process_registry p
       JOIN agent_run_attempts a ON a.id=p.run_attempt_id
       WHERE a.agent_run_id=? AND p.process_started_at IS NOT NULL`,
  ).get(blob(id))?.count);
  try {
    const created = await api("/api/workspaces/start", {
      mode: "worktree",
      name: "Outbox failure fixture",
      repos: [{ repo_id: repo.id, target_branch: "main" }],
      linked_issue: { issue_id: issue.id, remote_project_id: project.id },
      executor_config: { executor: "CODEX", execution_mode: "plan", permission_policy: "SUPERVISED" },
      prompt: "Ask a question during PLAN",
    });
    planId = created.agent_run.agent_run_id;
    const session = created.agent_run.state.session_id;
    const runStatus = async (id: string) => (await api(`/api/agent-runs/${id}`)).status;
    await expect.poll(() => runStatus(planId)).toBe("awaiting_input");
    expect(starts(planId)).toBe(1);
    const planQuestions = () => withFixtureDb((database) => database.prepare(
      "SELECT event_envelope FROM agent_events WHERE agent_run_id=? AND json_extract(event_envelope,'$.payload.type')='input_requested'",
    ).all(blob(planId)));
    expect(planQuestions()).toHaveLength(1);
    const [planQuestion] = planQuestions();
    const inputId = JSON.parse(String(planQuestion.event_envelope)).payload.data.input_id;
    expect(jobs(planId)).toEqual([]);

    const workspace = `/projects/${project.id}/issues/${issue.id}/workspaces/${created.workspace.id}`;
    await page.goto(`${workspace}?session_id=${session}&agent_run_id=${planId}`);
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: /Review history/ }).click();
    await expect.poll(() => runStatus(planId)).toBe("succeeded");
    await expect(page.getByText("Fixture plan after the answer.", { exact: true })).toBeVisible();
    const planAnswers = withFixtureDb((database) => database.prepare(
      "SELECT count(*) AS count FROM agent_events WHERE agent_run_id=? AND json_extract(event_envelope,'$.payload.type')='input_resolved' AND json_extract(event_envelope,'$.payload.data.input_id')=?",
    ).get(blob(planId), inputId)?.count);
    expect(planAnswers).toBeGreaterThan(0);
    expect(jobs(planId)).toEqual([]);

    const asyncRun = await api(`/api/sessions/${session}/follow-up`, {
      prompt: "Ask a nonblocking question and wait",
      executor_config: { executor: "CODEX", execution_mode: "code", permission_policy: "SUPERVISED" },
    });
    asyncId = asyncRun.agent_run_id;
    const pending = () => api(`/api/sessions/${session}/questions`);
    await expect.poll(async () => (await pending()).length).toBe(3);
    expect(await runStatus(asyncId)).toBe("running");
    expect(starts(asyncId)).toBe(1);
    const [question] = await pending();
    await api(`/api/sessions/${session}/questions/answer`, {
      request_id: randomUUID(),
      question_id: question.id,
      answer: "8443",
    });
    await expect.poll(async () => (await pending()).length).toBe(2);
    expect(await runStatus(asyncId)).toBe("running");
    expect(jobs(asyncId)).toEqual([]);
    const command = randomUUID();
    await api(`/api/agent-runs/${asyncId}/steer`, {
      command_id: command,
      idempotency_key: command,
      correlation_id: randomUUID(),
      created_at: new Date().toISOString(),
      content: "Finish fixture.",
    });
    await expect.poll(() => runStatus(asyncId)).toBe("succeeded");
    expect(await pending()).toEqual([]);
    expect(jobs(asyncId)).toEqual([]);
  } finally {
    withFixtureDb((database) => database.exec("DROP TRIGGER test_block_push_registration"));
  }
  await expect.poll(() => jobs(planId).map((job) => job.kind)).toEqual([
    "input_requested", "started", "succeeded",
  ]);
  await expect.poll(() => jobs(asyncId).map((job) => job.kind)).toEqual([
    "async_questions", "async_questions", "started", "succeeded",
  ]);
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

test("Goal and Code receive current mode instructions without a fixed execution strategy", async ({
  request,
}) => {
  const api = await configureFixture(request);
  const directory = join(process.env.LVK_REVIEW_TEST_ROOT!, randomUUID());
  mkdirSync(directory);
  const objective = "Complete the fixture. Do not start other Workspaces.";
  const goalConfig = { executor: "CODEX", execution_mode: "goal" };
  const created = await api("/api/workspaces/start", {
    mode: "direct_folder",
    name: "Goal policy fixture",
    repos: [],
    directory_path: directory,
    linked_issue: null,
    executor_config: goalConfig,
    prompt: objective,
  });
  const session = created.agent_run.state.session_id;
  const state = (id: string) => api(`/api/agent-runs/${id}`);
  const waitForRun = (id: string, status: string) =>
    expect.poll(async () => (await state(id)).status).toBe(status);
  const followUp = async (prompt: string, execution_mode: string) =>
    (
      await api(`/api/sessions/${session}/follow-up`, {
        prompt,
        executor_config: { executor: "CODEX", execution_mode },
      })
    ).agent_run_id;
  let nativeThread: string | undefined;
  const delivery = async (id: string, route: string) => {
    const { events }: AgentRunHistoryPage = await api(
      `/api/agent-runs/${id}/events`,
    );
    const receipt = events
      .flatMap(({ payload }) =>
        payload.type === "provider_extension" &&
        payload.data.provider_event === "instruction_delivery"
          ? [payload.data.payload as Record<string, string>]
          : [],
      )
      .find((value) => value.route === route && value.status === "accepted");
    expect(receipt?.role).toBe("developer");
    expect(receipt?.native_session_id).toBeTruthy();
    nativeThread ??= receipt!.native_session_id;
    expect(receipt!.native_session_id).toBe(nativeThread);
    return receipt!;
  };
  const checkAndFinishGoal = async (id: string, route: string) => {
    await expect
      .poll(async () => (await state(id)).goal?.status)
      .toBe("active");
    const { content } = await delivery(id, route);
    expect(content).toContain("The current LVK execution mode is GOAL.");
    expect(content).toContain("previous Runs are no longer in effect");
    expect(content).not.toContain("Choose how to reach the objective");
    if (route === "thread/inject_items") {
      expect(
        (await delivery(id, "thread/resume.developerInstructions")).content,
      ).toBe(content);
    }
    expect(content).not.toContain(objective);
    expect((await state(id)).goal.objective).toBe(objective);
    const command = randomUUID();
    await api(`/api/agent-runs/${id}/steer`, {
      command_id: command,
      idempotency_key: command,
      correlation_id: randomUUID(),
      created_at: new Date().toISOString(),
      content: "Finish fixture.",
    });
    await waitForRun(id, "succeeded");
  };

  const initial = created.agent_run.agent_run_id;
  await checkAndFinishGoal(initial, "thread/start.developerInstructions");
  const code = await followUp("Report the fixture result.", "code");
  await waitForRun(code, "succeeded");
  const { content: codeInstructions } = await delivery(
    code,
    "thread/inject_items",
  );
  expect(codeInstructions).toContain("The current LVK execution mode is CODE.");
  expect(codeInstructions).toContain("previous Runs are no longer in effect");
  expect(codeInstructions).not.toContain(
    "The current LVK execution mode is GOAL.",
  );
  for (let index = 0; index < 2; index++) {
    await checkAndFinishGoal(
      await followUp(objective, "goal"),
      "thread/inject_items",
    );
  }
});

test("Issue Goal uses current specifications and preserves edited draft text", async ({
  page,
  request,
}) => {
  const api = await configureFixture(request);
  const access = await (await request.get("/api/access/status")).json();
  const headers = {
    "x-lvk-csrf": access.csrf,
    Origin: process.env.LVK_E2E_BASE_URL!,
  };
  const board = async (
    path: string,
    data?: unknown,
    method = data === undefined ? "GET" : "POST",
  ) => {
    const response = await request.fetch(`/api/local/v1${path}`, {
      method,
      headers,
      data,
    });
    const text = await response.text();
    expect(response.ok(), text).toBeTruthy();
    return JSON.parse(text);
  };
  const { data: project } = await board("/projects", {
    key: "GOAL542",
    name: "Long Issue Goal fixture",
    color: "#008855",
  });
  const openStdio = (cwd?: string) => {
    const child = spawn(resolve("target/debug/lvk-mcp"), [], {
      cwd,
      env: {
        ...process.env,
        LVK_MCP_TOKEN_FILE: join(process.env.LVK_INSTANCE_DIR!, "data/access-internal.token"),
        VIBE_BACKEND_URL: `http://127.0.0.1:${process.env.BACKEND_PORT}`,
        LVK_MCP_BACKEND_URL: `http://127.0.0.1:${process.env.BACKEND_PORT}`,
      },
      stdio: ["pipe", "pipe", "pipe"],
    });
    child.stderr.resume();
    const stopped = new Promise<void>((done) =>
      child.once("close", () => done()),
    );
    const lines = createInterface({ input: child.stdout });
    const replies = lines[Symbol.asyncIterator]();
    let nextId = 0;
    const rpc = async (method: string, params: unknown) => {
      const id = ++nextId;
      child.stdin.write(
        JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n",
      );
      const line = await replies.next();
      expect(line.done).toBe(false);
      const value = JSON.parse(line.value!);
      expect(value.id).toBe(id);
      expect(value.error).toBeUndefined();
      return value.result;
    };
    return { child, lines, rpc, stopped };
  };
  const { child, lines, rpc, stopped } = openStdio();
  const tool = async (name: string, args: unknown, expectError = false) => {
    const result = await rpc("tools/call", { name, arguments: args });
    expect(result.isError === true, JSON.stringify(result)).toBe(expectError);
    return result.structuredContent ?? JSON.parse(result.content[0].text);
  };
  try {
    await rpc("initialize", {
      protocolVersion: "2025-03-26",
      capabilities: {},
      clientInfo: { name: "issue-goal-fixture", version: "1" },
    });
    child.stdin.write(
      JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" }) +
        "\n",
    );
    const catalog = await rpc("tools/list", {});
    const uploadTool = catalog.tools.find(
      (item: { name: string }) => item.name === "upload_issue_attachment",
    );
    expect(uploadTool.inputSchema.properties).toHaveProperty("path");
    expect(uploadTool._meta["openai/fileParams"]).toEqual(["file"]);
    for (const old of [
      "upload_attachment",
      "place_attachments",
      "get_attachment_operation",
    ]) {
      expect(
        catalog.tools.map((item: { name: string }) => item.name),
      ).not.toContain(old);
    }
    const { statuses: project_statuses } = await tool("get_project", {
      project_id: project.id,
    });
    const ready = project_statuses.find(
      (status: { name: string }) => status.name === "Ready",
    );
    const description = "## 合意仕様 🌏\n- Prüfen **النتيجة**.\n".repeat(400);
    expect([...description].length).toBeGreaterThan(9_253);
    const { data: issue } = await board("/issues", {
      project_id: project.id,
      status_id: ready.id,
      title: "Long Issue Goal",
      description,
      sort_order: 0,
      extension_metadata: {},
    });
    const versionsPath = `/issues/${issue.id}/versions`;
    const readIssue = async () => {
      const first = await tool("get_issue", { issue_id: issue.id });
      let description = first.description_page;
      for (let offset = first.next_offset; offset != null; ) {
        const page = await tool("get_issue", {
          issue_id: issue.id,
          offset,
          expected_revision: first.page_revision,
        });
        description += page.description_page;
        offset = page.next_offset;
      }
      return { ...first, description };
    };
    expect(await readIssue()).toMatchObject({
      id: issue.id,
      project_id: project.id,
      description,
    });

    const source = join(process.env.LVK_REVIEW_TEST_ROOT!, randomUUID());
    mkdirSync(source);
    execFileSync("git", ["-C", source, "init", "-b", "main"]);
    execFileSync("git", [
      "-C",
      source,
      "-c",
      "user.name=Fixture",
      "-c",
      "user.email=fixture@example.invalid",
      "commit",
      "--allow-empty",
      "-m",
      "initial",
    ]);
    const repo = await api("/api/repos", { path: source });
    await api(
      `/api/scratch/PROJECT_REPO_DEFAULTS/${project.id}`,
      {
        payload: {
          type: "PROJECT_REPO_DEFAULTS",
          data: { repos: [{ repo_id: repo.id, target_branch: "main" }] },
        },
      },
      "PUT",
    );
    const repoSelection = { repo_id: repo.id, target_branch: "main" };
    const createIssue = async (title: string, description: string) =>
      (
        await board("/issues", {
          project_id: project.id,
          status_id: ready.id,
          title,
          description,
          sort_order: 0,
          extension_metadata: {},
        })
      ).data;
    const editVersion = (
      issueId: string,
      versionId: string,
      revision: number,
      description: string,
    ) =>
      board(
        `/issues/${issueId}/versions/${versionId}`,
        {
          expected_revision: revision,
          description,
        },
        "PATCH",
      );
    const openIssueDraft = async (item: typeof issue, oldBody: string) => {
      await page.goto(`/projects/${project.id}/issues/${item.id}`);
      const saved = page.waitForResponse(
        (response) =>
          response.request().method() === "PUT" &&
          response.url().includes("/api/scratch/DRAFT_WORKSPACE/"),
      );
      await page
        .getByRole("button", { name: /^New single-agent attempt/ })
        .click();
      await page
        .getByRole("button", { name: "Use this workspace", exact: true })
        .click();
      const response = await saved;
      expect(response.ok(), await response.text()).toBeTruthy();
      expect(response.request().postDataJSON().payload.data).toMatchObject({
        issue_prefill: true,
        message: `${item.title}\n\n${oldBody.trim()}`,
      });
      await page.waitForURL(`**/issues/${item.id}/workspaces/create/*`);
    };
    const chooseWorkspaceAndGoal = async () => {
      await page
        .getByRole("button", { name: "Use this workspace", exact: true })
        .click();
      const mode = page.getByRole("button", {
        name: /^(Code|Review|Plan|Goal)$/,
      });
      await expect(mode).toBeVisible();
      if ((await mode.innerText()).trim() !== "Goal") {
        await mode.click();
        await page.getByRole("menuitem", { name: "Goal", exact: true }).click();
      }
    };
    const runState = (id: string) => api(`/api/agent-runs/${id}`);
    const waitForActive = (id: string) =>
      expect
        .poll(async () => {
          const run = await runState(id);
          return [run.status, run.goal?.status];
        })
        .toEqual(["running", "active"]);
    const instructions = async (id: string) => {
      const { events }: AgentRunHistoryPage = await api(
        `/api/agent-runs/${id}/events`,
      );
      return events
        .flatMap(({ payload }) => {
          if (
            payload.type !== "provider_extension" ||
            payload.data.provider_event !== "instruction_delivery"
          ) {
            return [];
          }
          const record = payload.data.payload as Record<string, string>;
          return record.role === "developer" && record.status === "accepted"
            ? [record.content]
            : [];
        })
        .join("\n");
    };
    const startFromBrowser = async (button: string, expectedPrompt: string) => {
      const launch = page.waitForResponse(
        (response) =>
          response.request().method() === "POST" &&
          new URL(response.url()).pathname === "/api/workspaces/start",
      );
      await page.getByRole("button", { name: button, exact: true }).click();
      const response = await launch;
      expect(response.request().postDataJSON().prompt).toBe(expectedPrompt);
      expect(response.ok(), await response.text()).toBeTruthy();
      const created = (await response.json()).data;
      const id = created.agent_run.agent_run_id;
      await waitForActive(id);
      return {
        objective: (await runState(id)).goal.objective as string,
        context: await instructions(id),
        workspace: created.workspace,
      };
    };

    await openIssueDraft(issue, description);
    const initial = await board(versionsPath);
    const createdVersion = await board(versionsPath, {
      request_id: randomUUID(),
      source_version_id: initial.current_version_id,
    });
    const versionId = createdVersion.created_version_id;
    const created = await board(`${versionsPath}/${versionId}`);
    const latestDescription = `${description}\n## Latest selected specification`;
    await editVersion(issue.id, versionId, created.revision, latestDescription);
    const before = await board(versionsPath);
    expect(before.current_version_id).toBe(versionId);
    expect((await readIssue()).description).toBe(latestDescription);
    await page.reload();
    await chooseWorkspaceAndGoal();
    const png = readFileSync(resolve("packages/public/favicon.png"));
    const upload = async (path: string, name: string) => {
      const response = await request.post(path, {
        headers,
        multipart: {
          image: { name, mimeType: "image/png", buffer: png },
        },
      });
      const body = await response.json();
      expect(response.ok(), JSON.stringify(body)).toBeTruthy();
      expect(body.success).toBe(true);
      return body.data;
    };
    const directAttachment = await upload(
      `/api/local/projects/${project.id}/issues/${issue.id}/attachments`,
      "goal-issue-fixture.png",
    );
    const uiImage = await rpc("tools/call", {
      name: "get_issue_attachment",
      arguments: { issue_id: issue.id, attachment_id: directAttachment.id },
    });
    const image = uiImage.content.find(
      (content: { type: string }) => content.type === "image",
    );
    expect(image.mimeType).toBe("image/png");
    expect(Buffer.from(image.data, "base64")).toEqual(png);
    const {
      objective: standardObjective,
      context: standardContext,
      workspace: standardWorkspace,
    } = await startFromBrowser("Create", "");
    expect(standardContext).toContain(`"version_id":"${versionId}"`);
    expect(standardContext).toContain('"version_revision":1');
    expect(standardContext).toContain("get_issue({})");
    expect(standardContext).toContain(".lvk/attachments/");
    expect(standardObjective).toContain("Report the verification evidence");
    expect(standardObjective).not.toContain("Prüfen");
    expect(standardObjective).not.toContain("version_id");
    expect(standardObjective).not.toContain(".lvk/attachments/");
    const placed = (workspace: string, attachment: { file_path: string }) =>
      readFileSync(join(workspace, attachment.file_path));
    expect(placed(standardWorkspace.container_ref, directAttachment)).toEqual(
      png,
    );
    const chatAttachment = await upload(
      `/api/workspaces/${standardWorkspace.id}/attachments/upload`,
      "goal-chat-fixture.png",
    );
    expect(chatAttachment.issue_id).toBe(issue.id);
    const root = standardWorkspace.container_ref;
    const sourcePath = ".lvk/local/stdio-goal-evidence.png";
    mkdirSync(join(root, ".lvk/local"), { recursive: true });
    writeFileSync(join(root, sourcePath), png);
    const scoped = openStdio(root);
    let mcpAttachment;
    const priorWorkspaces = (await api("/api/workspaces")).length;
    try {
      await scoped.rpc("initialize", {
        protocolVersion: "2025-03-26",
        capabilities: {},
        clientInfo: { name: "workspace-attachment-fixture", version: "1" },
      });
      scoped.child.stdin.write(
        JSON.stringify({
          jsonrpc: "2.0",
          method: "notifications/initialized",
        }) + "\n",
      );
      const result = await scoped.rpc("tools/call", {
        name: "upload_issue_attachment",
        arguments: {
          issue_id: issue.id,
          request_id: randomUUID(),
          path: sourcePath,
        },
      });
      expect(result.isError, JSON.stringify(result)).toBe(false);
      expect(result.structuredContent).toMatchObject({
        status: "succeeded",
        result: { saved: true, placed: false, execution_started: false },
      });
      mcpAttachment = result.structuredContent.result.attachment;
    } finally {
      scoped.lines.close();
      scoped.child.stdin.end();
      await scoped.stopped;
    }
    expect(readFileSync(join(root, sourcePath))).toEqual(png);
    expect(readdirSync(join(root, ".lvk/attachments"))).not.toContain(
      mcpAttachment.file_path.split("/").at(-1),
    );
    expect((await api("/api/workspaces")).length).toBe(priorWorkspaces);
    const materialPage = await page.context().newPage();
    try {
      await materialPage.goto(`/projects/${project.id}/issues/${issue.id}`);
      await expect(
        materialPage.getByText(mcpAttachment.original_name, { exact: true }),
      ).toBeVisible();
    } finally {
      await materialPage.close();
    }
    const explicit = "  /status の表示を改善する。重い試験は直列で実行する。🌏  ";
    const input = {
      issue_id: issue.id,
      name: issue.title,
      request_id: randomUUID(),
      expected_revision: (await readIssue()).revision,
      engine: "CODEX",
      execution_mode: "goal",
      repositories: [{ repository_id: repo.id, target_branch: "main" }],
      goal_objective: explicit,
    };
    const started = await tool("start_workspace", input);
    expect(started.status, JSON.stringify(started)).toBe("succeeded");
    const runId = started.result.run_id;
    await waitForActive(runId);
    const objective = (await runState(runId)).goal.objective;
    expect(objective).toBe(explicit);
    const context = await instructions(runId);
    expect(context).toContain(`"version_id":"${before.current_version_id}"`);
    expect(context).toContain(".lvk/attachments/");
    expect(context).not.toContain("LVK MCP operation");
    expect(context).not.toContain(explicit);
    const workspace = await api(
      `/api/workspaces/${started.result.workspace_id}`,
    );
    expect(placed(workspace.container_ref, directAttachment)).toEqual(png);
    expect(placed(workspace.container_ref, chatAttachment)).toEqual(png);
    expect(placed(workspace.container_ref, mcpAttachment)).toEqual(png);
    expect((await tool("start_workspace", input)).result.run_id).toBe(
      runId,
    );

    const workspaces = (await api("/api/workspaces")).length;
    const listWorktrees = () =>
      execFileSync("git", ["-C", source, "worktree", "list", "--porcelain"], {
        encoding: "utf8",
      });
    const worktrees = listWorktrees();
    const legacy = await tool(
      "start_workspace",
      {
        ...input,
        request_id: randomUUID(),
        attachment_ids: [directAttachment.id],
      },
      true,
    );
    expect(legacy.error).toMatchObject({
      category: "validation",
      outcome: "failed",
    });
    expect((await api("/api/workspaces")).length).toBe(workspaces);
    expect(listWorktrees()).toBe(worktrees);

    const maxSupplied = 4_000;
    const rejected = await tool(
      "start_workspace",
      {
        ...input,
        request_id: randomUUID(),
        expected_revision: (await readIssue()).revision,
        goal_objective: "/fast " + "🌏".repeat(maxSupplied - 5),
      },
      true,
    );
    expect(rejected.status).toBe("failed");
    expect(rejected.result.message).toContain(
      "4001 characters; maximum is 4000",
    );
    expect((await api("/api/workspaces")).length).toBe(workspaces);
    expect(listWorktrees()).toBe(worktrees);

    const exact = await tool("start_workspace", {
      ...input,
      request_id: randomUUID(),
      expected_revision: (await readIssue()).revision,
      goal_objective: "🌏".repeat(maxSupplied),
    });
    expect(exact.status).toBe("succeeded");
    const exactId = exact.result.run_id;
    await waitForActive(exactId);
    expect([...(await runState(exactId)).goal.objective]).toHaveLength(4_000);

    expect(await board(versionsPath)).toEqual(before);
    expect((await readIssue()).description).toBe(latestDescription);

    const current = before.versions.find(
      (v: { id: string }) => v.id === before.current_version_id,
    );
    const changed = `${latestDescription}\n## 合意済みの追記`;
    const updated = await tool("update_issue_version", {
      project_id: project.id,
      issue_id: issue.id,
      request_id: randomUUID(),
      version_id: current.id,
      edit_token: (await tool("get_issue_version", { version_id: current.id })).edit_token,
      description: changed,
    });
    expect(updated.status).toBe("succeeded");
    const command = randomUUID();
    await api(`/api/agent-runs/${runId}/steer`, {
      command_id: command,
      idempotency_key: command,
      correlation_id: randomUUID(),
      created_at: new Date().toISOString(),
      content: "Re-read the approved current specification using get_issue.",
    });
    expect((await readIssue()).description).toBe(changed);
    expect((await runState(runId)).goal.objective).toBe(objective);

    // Model an interrupted provider with an active saved Goal in the isolated fixture.
    await expect.poll(async () => (await runState(runId)).status).toBe("succeeded");
    const traceDir = process.env.LVK_REVIEW_FIXTURE_TRACE!;
    const beforeResume = new Set(readdirSync(traceDir));
    const savedGoal = readdirSync(join(traceDir, ".."))
      .filter((name) => name.endsWith(".goal.json"))
      .map((name) => join(traceDir, "..", name))
      .find((path) => JSON.parse(readFileSync(path, "utf8")).objective === explicit)!;
    writeFileSync(savedGoal, JSON.stringify({
      ...JSON.parse(readFileSync(savedGoal, "utf8")),
      status: "active", tokenBudget: 10000, tokensUsed: 13, timeUsedSeconds: 7,
    }));
    const resumed = await api("/api/sessions/" + (await runState(runId)).session_id + "/follow-up", {
      prompt: "/goal resume",
      executor_config: { executor: "CODEX", execution_mode: "goal" },
    });
    await waitForActive(resumed.agent_run_id);
    expect((await runState(resumed.agent_run_id)).goal).toMatchObject({
      objective: explicit, token_budget: 10000, tokens_used: 13, time_used_seconds: 7,
    });
    expect(await instructions(resumed.agent_run_id)).toContain("report the blocker and stop");
    const calls = readdirSync(traceDir)
      .filter((name) => !beforeResume.has(name) && name.endsWith(".jsonl"))
      .map((name) => readFileSync(join(traceDir, name), "utf8").trim().split("\n")
        .filter(Boolean).map((line) => JSON.parse(line)))
      .find((rows) => rows.some((row) => row.goal_status === "paused"))!;
    expect(calls.find((row) => row.method === "thread/resume").lvk_bound).toBe(true);
    expect(calls.filter((row) => ["thread/goal/set", "thread/resume", "thread/inject_items"].includes(row.method))
      .map((row) => row.goal_status ?? row.method)).toEqual([
        "paused", "thread/resume", "thread/inject_items", "active",
      ]);
    const finish = randomUUID();
    await api("/api/agent-runs/" + resumed.agent_run_id + "/steer", {
      command_id: finish, idempotency_key: finish, correlation_id: randomUUID(),
      created_at: new Date().toISOString(), content: "Finish resumed fixture.",
    });
    await expect.poll(async () => (await runState(resumed.agent_run_id)).status).toBe("succeeded");

    const shortIssue = await createIssue(
      "Short Issue Goal",
      "Superseded short text",
    );
    await openIssueDraft(shortIssue, shortIssue.description);
    const shortVersions = await board(`/issues/${shortIssue.id}/versions`);
    const shortCurrent = shortVersions.versions.find(
      (version: { id: string }) =>
        version.id === shortVersions.current_version_id,
    );
    await editVersion(
      shortIssue.id,
      shortCurrent.id,
      shortCurrent.revision,
      "Current short text",
    );
    await page.reload();
    await chooseWorkspaceAndGoal();
    const short = await startFromBrowser("Create", "");
    expect(short.context).toContain(`"version_id":"${shortCurrent.id}"`);
    expect(short.context).toContain('"version_revision":1');
    expect(short.objective).toBe(standardObjective);

    const editedIssue = await createIssue(
      "Goal with an edited draft",
      "Initial editor content",
    );
    await openIssueDraft(editedIssue, editedIssue.description);
    await chooseWorkspaceAndGoal();
    const typed = "実装範囲を限定し、検証を直列に実行する。🌏";
    await page.getByRole("textbox", { name: "Markdown editor" }).fill(typed);
    const typedPath = new URL(page.url()).pathname;
    const typedScratch = `/api/scratch/DRAFT_WORKSPACE/${typedPath.split("/").at(-1)}`;
    await expect
      .poll(async () => (await api(typedScratch)).payload.data)
      .toMatchObject({
        message: typed,
        issue_prefill: false,
      });
    const editedVersions = await board(`/issues/${editedIssue.id}/versions`);
    const editedCurrent = editedVersions.versions.find(
      (version: { id: string }) =>
        version.id === editedVersions.current_version_id,
    );
    await editVersion(
      editedIssue.id,
      editedCurrent.id,
      editedCurrent.revision,
      "Updated after typing",
    );
    await page.reload();
    await chooseWorkspaceAndGoal();
    const edited = await startFromBrowser("Create", typed);
    expect(edited.objective).toBe(typed);
    expect(edited.context).toContain(`"version_id":"${editedCurrent.id}"`);
    expect(edited.context).toContain('"version_revision":1');
    expect(edited.context).not.toContain("Initial editor content");

    const legacyId = randomUUID();
    await api(
      `/api/scratch/DRAFT_WORKSPACE/${legacyId}`,
      {
        payload: {
          type: "DRAFT_WORKSPACE",
          data: {
            message: "Unclassified legacy draft",
            repos: [repoSelection],
            linked_issue: {
              issue_id: editedIssue.id,
              remote_project_id: project.id,
              title: editedIssue.title,
              simple_id: editedIssue.simple_id,
            },
            executor_config: { executor: "CODEX", execution_mode: "goal" },
          },
        },
      },
      "PUT",
    );
    await page.goto(
      `/projects/${project.id}/issues/${editedIssue.id}/workspaces/create/${legacyId}`,
    );
    await chooseWorkspaceAndGoal();
    await expect(
      page.getByRole("textbox", { name: "Markdown editor" }),
    ).toHaveText("Unclassified legacy draft");
    await expect(
      page.getByRole("button", { name: "Create", exact: true }),
    ).toBeDisabled();
    const { objective: recovered } = await startFromBrowser(
      "Start Goal with current Issue",
      "",
    );
    expect(recovered).toContain("Report the verification evidence");
    expect(recovered).not.toContain("Unclassified legacy draft");

    const stdioBody = "Review the saved browser behavior.";
    const stdioCriteria = "Confirm the current version can be retrieved.";
    const { data: stdioIssue } = await board("/issues", {
      project_id: project.id,
      status_id: ready.id,
      title: "Issue specification launch fixture",
      description: stdioBody,
      acceptance_criteria: stdioCriteria,
      sort_order: 0,
      extension_metadata: {},
    });
    const stdioStart = {
      issue_id: stdioIssue.id,
      expected_revision: (await tool("get_issue", { issue_id: stdioIssue.id })).revision,
      name: stdioIssue.title,
      engine: "CODEX",
      repositories: [{ repository_id: repo.id, target_branch: "main" }],
    };
    const initialPrompt = async (id: string) => {
      const { events }: AgentRunHistoryPage = await api(
        `/api/agent-runs/${id}/events`,
      );
      return events.flatMap(({ payload }) =>
        payload.type === "message" && payload.data.message.role === "user"
          ? [payload.data.message.content]
          : [],
      )[0];
    };
    const saved = await tool("start_workspace", {
      ...stdioStart,
      request_id: randomUUID(),
      execution_mode: "review",
    });
    expect(saved.status, JSON.stringify(saved)).toBe("succeeded");
    await expect
      .poll(() => initialPrompt(saved.result.run_id))
      .toBe(
        `${stdioIssue.title}\n\n${stdioBody}\n\n## Acceptance Criteria\n\n${stdioCriteria}`,
      );

    // Completion of the first Run can move the linked Issue on the Board.
    // Observe its revision after that transition before the next launch.
    await expect.poll(async () => (await runState(saved.result.run_id)).status).toBe("succeeded");
    const manual = "Outline the browser investigation and stop.";
    const explicitStart = {
      ...stdioStart,
      expected_revision: (await tool("get_issue", { issue_id: stdioIssue.id })).revision,
      request_id: randomUUID(),
      execution_mode: "plan",
      prompt: manual,
    };
    const planned = await tool("start_workspace", explicitStart);
    expect(planned.status, JSON.stringify(planned)).toBe("succeeded");
    await expect
      .poll(() => initialPrompt(planned.result.run_id))
      .toBe(manual);
    await expect
      .poll(() => instructions(planned.result.run_id))
      .toContain("get_issue({})");
    const plannedContext = await instructions(planned.result.run_id);
    expect(plannedContext).toContain(`"issue_id":"${stdioIssue.id}"`);
    expect(plannedContext).not.toContain(stdioBody);
    expect(plannedContext).not.toContain(stdioCriteria);
    expect(
      (await tool("start_workspace", explicitStart)).result.run_id,
    ).toBe(planned.result.run_id);
  } finally {
    lines.close();
    child.stdin.end();
    child.kill("SIGTERM");
    await stopped;
  }
});

import { expect, test } from "@playwright/test";

for (const mobile of [false, true]) {
  test(`validation choice survives retries and history (${mobile ? "mobile dark" : "desktop light"})`, async ({
    page,
  }) => {
    await page.setViewportSize(
      mobile ? { width: 390, height: 844 } : { width: 1280, height: 900 },
    );
    const requests: any[] = [];
    const runs: any[] = [];
    let fail = true;
    let config = { integration_skip_validation: false };
    await page.route("**/api/**", async (route) => {
      const req = route.request();
      const path = new URL(req.url()).pathname;
      const reply = (data: unknown) =>
        route.fulfill({ json: { success: true, data } });
      if (path === "/api/info") return reply({ config });
      if (path === "/api/config") {
        config = req.postDataJSON();
        return reply(config);
      }
      if (path.endsWith("/repositories"))
        return reply([{ id: "repo", display_name: "Example repo" }]);
      if (path === "/api/repos/repo/memory")
        return reply({ documentation_mode: "disabled" });
      if (path.endsWith("/parallel-context"))
        return reply({
          activities: [
            {
              current_issue_id: "card",
              workspace_id: "workspace",
              observed_head_oid: "a".repeat(40),
              branch: "feature",
              target_branch: "main",
              active_agent_runs: 0,
              active_scripts: 0,
            },
          ],
          next_workspace: null,
        });
      if (path === "/api/integrations" && req.method() === "GET")
        return reply(runs);
      if (path === "/api/integrations" && req.method() === "POST") {
        const body = req.postDataJSON();
        requests.push(body);
        if (fail)
          return route.fulfill({
            status: 503,
            json: { message: "Fixture retry" },
          });
        const run = {
          id: `run-${runs.length}`,
          status: "succeeded",
          workspace_id: "agent-workspace",
          target_ref: "refs/heads/main",
          created_at: "2026-10-18",
          payload: {
            skip_validation: body.skip_validation,
            published: true,
            sources: [],
            // A stored legacy report must not replace the normal Run conversation.
            semantic_summary: "Legacy dedicated report",
          },
        };
        runs.push(run);
        return reply(run);
      }
      return route.fulfill({
        status: 404,
        json: { message: `Unexpected: ${path}` },
      });
    });
    const open = async () => {
      await page.goto("/");
      await page.evaluate(
        (dark) => document.documentElement.classList.toggle("dark", dark),
        mobile,
      );
      await page
        .getByRole("button", { name: "Integrate / Auto Merge" })
        .click();
    };
    const select = async () => {
      await page.getByLabel("Auto-merge repository").selectOption("repo");
      await page.getByLabel("Auto-merge target branch").selectOption("main");
      await page.getByLabel("LVK-1: Example change").check();
      await page
        .getByLabel("Adopted Workspace for Example change")
        .selectOption("workspace");
    };
    await open();
    const skip = page.getByRole("checkbox", {
      name: /Skip additional verification/,
    });
    await expect(skip).not.toBeChecked();
    await expect(page.getByText(/No skip requested/)).toBeVisible();
    await select();
    const start = page.getByRole("button", {
      name: "Start Auto-merge",
    });
    await start.click();
    await expect(page.getByRole("alert")).toContainText("Fixture retry");
    expect(requests[0].skip_validation).toBe(false);
    expect(requests[0].selections[0].expected_commit).toBe("a".repeat(40));
    await skip.click();
    await expect(skip).toBeChecked();
    await start.click();
    await expect.poll(() => requests.length).toBe(2);
    expect(requests[1].request_id).not.toBe(requests[0].request_id);
    expect(requests[1].skip_validation).toBe(true);
    fail = false;
    await expect(start).toBeEnabled();
    await start.click();
    await expect(page.getByText("Succeeded", { exact: true })).toBeVisible();
    expect(requests[2]).toEqual(requests[1]);
    await expect(skip).toBeChecked();
    // A fresh page reads the persisted choice from server configuration, not local form state.
    await open();
    await expect(page.getByText("Succeeded", { exact: true })).toBeVisible();
    await expect(skip).toBeChecked();
    await expect(
      page.getByText(/Skip requested for additional verification/),
    ).toBeVisible();
    await expect(page.getByText("Legacy dedicated report")).toHaveCount(0);
    const conversation = page.getByRole("button", {
      name: "Open agent conversation and questions",
    });
    await expect(conversation).toBeVisible();
    await page.screenshot({
      path: `test-results/integration-skip/${mobile ? "mobile-dark" : "desktop-light"}.png`,
      fullPage: true,
    });
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= window.innerWidth,
      ),
    ).toBe(true);
    await select();
    await skip.click();
    await expect(skip).not.toBeChecked();
    await start.click();
    await expect.poll(() => requests.length).toBe(4);
    expect(requests[3].skip_validation).toBe(false);
    await expect(conversation).toHaveCount(2);
    await conversation.first().click();
    await expect(page).toHaveURL(/#agent-workspace$/);
  });
}

test("a stopped Workspace requires an explicit pre-Wiki choice, including on retry", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const code = "c".repeat(40);
  const requests: unknown[] = [];
  const stopped = {
    current_issue_id: "card",
    workspace_id: "stopped",
    observed_head_oid: "a".repeat(40),
    integration_code_commit: code,
    branch: "stopped",
    target_branch: "main",
    active_agent_runs: 0,
    active_scripts: 0,
  };
  await page.route("**/api/**", async (route) => {
    const req = route.request();
    const path = new URL(req.url()).pathname;
    const reply = (data: unknown) =>
      route.fulfill({ json: { success: true, data } });
    if (path === "/api/info") return reply({ config: {} });
    if (path.endsWith("/repositories"))
      return reply([{ id: "repo", display_name: "Example repo" }]);
    if (path === "/api/repos/repo/memory")
      return reply({ documentation_mode: "openwiki" });
    if (path.endsWith("/parallel-context"))
      return reply({
        activities: [
          stopped,
          {
            ...stopped,
            branch: "missing",
            workspace_id: "missing",
            integration_code_commit: null,
          },
        ],
        next_workspace: null,
      });
    if (path === "/api/integrations" && req.method() === "GET")
      return reply([]);
    if (path === "/api/integrations" && req.method() === "POST") {
      requests.push(req.postDataJSON());
      return route.fulfill({ status: 503, json: { message: "Fixture retry" } });
    }
    return route.fulfill({ status: 404 });
  });
  await page.goto("/");
  await page.getByRole("button", { name: "Open stopped Workspace" }).click();
  const start = page.getByRole("button", { name: "Start Auto-merge" });
  const source = page.getByLabel("Adopted Workspace for Example change");
  await expect(source).toHaveValue("");
  await expect(start).toBeDisabled();
  await expect(source.locator('option[value="missing"]')).toBeDisabled();
  await expect(source.locator('option[value="missing"]')).toHaveText(
    /Code before Wiki unavailable/,
  );
  await source.selectOption("stopped");
  const selectedCode = page.getByText("Code before Wiki " + code, {
    exact: true,
  });
  await expect(selectedCode).toBeVisible();
  await selectedCode.scrollIntoViewIfNeeded();
  await page.screenshot({ path: "test-results/integration-skip/pre-wiki.png" });
  await start.click();
  await expect(page.getByRole("alert")).toContainText("Fixture retry");
  expect(requests[0]).toMatchObject({
    selections: [
      { card_id: "card", workspace_id: "stopped", expected_commit: code },
    ],
  });
  await start.click();
  await expect.poll(() => requests.length).toBe(2);
  expect(requests[1]).toEqual(requests[0]);
});

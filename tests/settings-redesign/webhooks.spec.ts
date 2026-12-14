import { switchLanguage } from "./i18n-support";
import { expect, test } from "@playwright/test";

const events = [
  "issue.created",
  "issue.updated",
  "issue.status_changed",
  "issue.archived",
  "issue.comment_added",
  "workspace.created",
  "workspace.archived",
  "session.created",
  "run.started",
  "run.succeeded",
  "run.failed",
  "run.cancelled",
  "question.requested",
  "question.answered",
  "question.expired",
  "approval.requested",
  "approval.resolved",
  "auto_merge.succeeded",
  "auto_merge.failed",
];

test("Webhook settings are hidden from members, even via direct selection", async ({
  page,
}) => {
  await page.goto("/?role=member&section=webhooks&lang=en");
  await page.getByText("設定を開く", { exact: true }).click();
  await expect(page.getByRole("navigation")).toBeVisible();
  await expect(page.getByText("Webhooks", { exact: true })).toHaveCount(0);
  expect(
    await page.evaluate(
      () =>
        (window as Window & { __settingsFixtureCalls: string[] })
          .__settingsFixtureCalls,
    ),
  ).not.toContain("/api/webhooks");
});

for (const [width, theme] of [
  [1280, "light"],
  [360, "dark"],
] as const) {
  test(`Webhook administrator configures a destination at ${width}px`, async ({
    page,
  }, info) => {
    const writes: unknown[] = [];
    const destinations: unknown[] = [];
    await page.setViewportSize({ width, height: 840 });
    await page.route("**/api/webhooks**", async (route) => {
      const request = route.request();
      if (request.method() === "GET") {
        return route.fulfill({
          json: {
            events,
            projects: [
              ["one", "Project A"],
              ["two", "Project B"],
            ],
            destinations,
          },
        });
      }
      if (request.method() === "DELETE") {
        destinations.length = 0;
        return route.fulfill({ status: 204 });
      }
      const body = request.postDataJSON();
      writes.push(body);
      destinations[0] = {
        id: "dest",
        revision: "rev",
        name: body.name,
        enabled: body.enabled,
        project_ids: body.project_ids,
        events: body.events,
        origin: "https://example.org",
        has_auth: body.auth.mode !== "remove",
      };
      await route.fulfill({ json: destinations[0] });
    });
    await page.goto(`/?auth=local&theme=${theme}&lang=en`);
    await page.getByText("設定を開く", { exact: true }).click();
    await page
      .getByRole("navigation")
      .getByText("Webhooks", { exact: true })
      .click();
    const button = (name: string) =>
      page.getByRole("button", { name, exact: true });
    await button("Add destination").click();
    await expect(button("Save")).toBeDisabled();
    await page.getByLabel("Display name", { exact: true }).fill("Inbox");
    const url = page.locator("#webhook-url");
    await expect(url).toHaveAttribute("type", "password");
    await url.fill("https://example.org/hidden-path");
    await page.locator("#webhook-auth").click();
    await page.getByRole("menuitem", { name: "Set a new HTTP header" }).click();
    await page.locator("#webhook-header").fill("X-Secret");
    await page.locator("#webhook-value").fill("private-value");
    await page.getByLabel("Project A").check();
    await button("Select all").click();
    await expect(page.getByText("Events selected · 19")).toBeVisible();
    await button("Clear selection").click();
    await expect(button("Save")).toBeDisabled();
    await page.getByLabel("issue.comment_added").check();
    await page.screenshot({ path: info.outputPath("events.png") });
    expect(
      await page
        .getByRole("dialog")
        .evaluate((el) => el.scrollWidth <= el.clientWidth),
    ).toBe(true);
    await button("Save").click();
    await expect(page.getByText("Inbox", { exact: true })).toBeVisible();
    expect(writes[0]).toEqual({
      revision: null,
      name: "Inbox",
      enabled: true,
      project_ids: ["one"],
      events: ["issue.comment_added"],
      url: "https://example.org/hidden-path",
      auth: { mode: "replace", name: "X-Secret", value: "private-value" },
    });
    await page.screenshot({ path: info.outputPath("list.png") });
    await button("Edit").click();
    await expect(url).toHaveValue("");
    await expect(page.locator("#webhook-value")).toHaveCount(0);
    await expect(page.getByText(/Keep saved header/)).toBeVisible();
    await url.fill("https://example.org/new");
    await expect(button("Save")).toBeDisabled();
    await page.locator("#webhook-auth").click();
    await page.getByRole("menuitem", { name: "No authentication" }).click();
    await page.locator("#webhook-all-projects").check();
    await page.locator("#webhook-enabled").uncheck();
    await button("Save").click();
    await expect(page.getByText(/Disabled · All Projects/)).toBeVisible();
    expect(writes[1]).toMatchObject({
      revision: "rev",
      auth: { mode: "remove" },
      project_ids: null,
      enabled: false,
    });
    await button("Delete").click();
    await page
      .getByRole("dialog", { name: "Delete Inbox?" })
      .getByRole("button", { name: "Delete", exact: true })
      .click();
    await expect(page.getByText("Inbox", { exact: true })).toHaveCount(0);
  });
}

test("administrators can keep existing credentials across locale changes and server rejection", async ({
  page,
}) => {
  const writes: unknown[] = [];
  await page.route("**/api/webhooks**", async (route) => {
    if (route.request().method() === "GET")
      return route.fulfill({
        json: {
          events,
          projects: [],
          destinations: [
            {
              id: "existing",
              revision: "v1",
              name: "Ops",
              enabled: true,
              project_ids: null,
              events: ["run.failed"],
              origin: "https://example.org",
              has_auth: true,
            },
          ],
        },
      });
    writes.push(route.request().postDataJSON());
    await route.fulfill({ status: 400, body: "private failure details" });
  });
  await page.goto("/?auth=local&section=webhooks&lang=en");
  await page.getByText("設定を開く", { exact: true }).click();
  await page.getByRole("button", { name: "Edit", exact: true }).click();
  await page.locator("#webhook-name").fill("New name");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("Check the URL");
  expect(writes).toEqual([
    {
      name: "New name",
      enabled: true,
      url: null,
      auth: { mode: "keep" },
      project_ids: null,
      events: ["run.failed"],
      revision: "v1",
    },
  ]);
  for (const [lang, header] of [
    ["ko", "전송 대상 편집"],
    ["zh-Hans", "编辑接收端"],
    ["zh-Hant", "編輯接收端"],
    ["fr", "Modifier la destination"],
    ["es", "Editar destino"],
    ["ja", "送信先を編集"],
  ]) {
    await switchLanguage(page, lang);
    await expect(page.getByRole("heading", { name: header })).toBeVisible();
  }
  await expect(page.getByRole("alert")).toContainText("URL、ヘッダー");
  await expect(page.locator("#webhook-name")).toHaveValue("New name");
  await expect(page.getByText("private failure details")).toHaveCount(0);
});

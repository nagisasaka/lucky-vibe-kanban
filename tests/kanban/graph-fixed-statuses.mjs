import { DatabaseSync } from "node:sqlite";
import { expect } from "@playwright/test";

export async function verifyGraphFixedStatuses({
  page,
  api,
  project,
  database,
  createIssue,
}) {
  const { project_statuses: statuses } = await api(
    `/api/local/v1/fallback/project_statuses?project_id=${project}`,
  );
  const status = (kind) => statuses.find((row) => row.kind === kind);
  if (!status("done") || !status("cancelled")) return false;

  const addColumn = (name, hidden, sort_order) =>
    api("/api/local/v1/project_statuses", "POST", {
      project_id: project,
      name,
      hidden,
      sort_order,
      color: "210 60% 45%",
    });
  const hidden = await addColumn("Hidden non-terminal", true, 990);
  const rightmost = await addColumn("Rightmost non-terminal", false, 1000);
  const cases = [
    { column: status("done"), name: "Resolved by Done", resolved: true },
    {
      column: status("cancelled"),
      name: "Resolved by Cancelled",
      resolved: true,
    },
    {
      column: hidden,
      name: "Blocked by hidden custom column",
      resolved: false,
    },
    {
      column: rightmost,
      name: "Blocked by rightmost custom column",
      resolved: false,
    },
  ];

  for (const example of cases) {
    const blocker = await createIssue(
      `Blocker in ${example.column.name}`,
      example.column,
      1,
    );
    const blocked = await createIssue(
      example.name,
      status("ready"),
      1024 + cases.indexOf(example),
    );
    await api("/api/local/v1/issue_relationships", "POST", {
      issue_id: blocker.id,
      related_issue_id: blocked.id,
      relationship_type: "blocking",
    });
  }
  const archived = await createIssue(
    "Archived graph history",
    status("done"),
    42,
  );
  const db = new DatabaseSync(database);
  try {
    db.prepare("UPDATE local_issues SET archived = 1 WHERE id = ?").run(
      Buffer.from(archived.id.replaceAll("-", ""), "hex"),
    );
  } finally {
    db.close();
  }

  // Ensure the graph's status poll has seen the additions before regenerating.
  await expect(
    page.getByText("Graph inputs changed.", { exact: false }),
  ).toBeVisible({ timeout: 15000 });
  await page.getByRole("button", { name: "Regenerate", exact: true }).click();
  const current = await api(`/api/projects/${project}/kanban-graph`);
  const issueCount = current.issue_ids.length;
  await expect(
    page.getByText(`${issueCount} shown / ${issueCount} issues`, {
      exact: true,
    }),
  ).toBeVisible();
  const search = page.getByPlaceholder("Search issues...");
  const reset = page.getByRole("button", { name: "Reset to initial view" });
  await page
    .getByRole("checkbox", { name: "Include related issues" })
    .uncheck();
  const node = (title) =>
    page.locator(".react-flow__node button:enabled").filter({ hasText: title });
  for (const title of [
    "Archived graph history",
    "Blocker in Cancelled",
    "Blocker in Hidden non-terminal",
  ]) {
    await search.fill(title);
    await expect(reset).toBeEnabled();
    await reset.click();
    await expect(node(title)).toHaveCount(1);
  }
  await search.clear();
  await page.getByRole("button", { name: "Filters", exact: true }).click();
  await page
    .getByText("Hide blocked", { exact: true })
    .locator("..")
    .getByRole("switch")
    .click();
  await page.keyboard.press("Escape");
  for (const { name, resolved } of cases) {
    await search.fill(name);
    await expect(
      page.getByText(`${resolved ? 1 : 0} shown / ${issueCount} issues`),
    ).toBeVisible();
    if (resolved) {
      await reset.click();
      await expect(node(name)).toHaveCount(1);
    }
  }
  await search.clear();
  return true;
}

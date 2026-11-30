import assert from "node:assert/strict";
import { expect } from "@playwright/test";

export async function verifyGraphSelectionActions(
  page,
  {
    graphUrl,
    issue,
    neighbor,
    query = issue.simple_id,
    expandedQuery,
    priority,
    savedFilter,
  },
) {
  const graph = page.getByLabel("Issue graph", { exact: true });
  const search = page.getByPlaceholder("Search issues...");
  const card = (id) =>
    graph.locator(`.react-flow__node[data-id="${id}"] > .graph-issue-card`);
  const promotion = graph.getByRole("button", {
    name: "Use this card as the starting point",
  });
  const home = graph.getByRole("button", { name: "Reset to initial view" });
  const details = page.locator("#graph-panel-details");
  const params = () => new URL(page.url()).searchParams;
  const camera = () =>
    graph
      .locator(".react-flow__viewport")
      .evaluate((node) => node.style.transform);
  const rendered = () =>
    graph.evaluate((root) => {
      const area = root.getBoundingClientRect();
      return Array.from(
        root.querySelectorAll(".graph-issue-card:enabled"),
        (node) => {
          const box = node.getBoundingClientRect();
          return {
            id: node.parentElement.dataset.id,
            position: node.parentElement.style.transform,
            inside:
              box.left >= area.left + 23 &&
              box.top >= area.top + 46 &&
              box.right <= area.right - 23 &&
              box.bottom <= area.bottom - 23,
          };
        },
      ).sort((a, b) => a.id.localeCompare(b.id));
    });
  const headingCount = async () => {
    const heading = await page
      .locator(".kanban-graph")
      .getByRole("heading")
      .textContent();
    return Number(heading.match(/ (\d+) issues?$/)?.[1]);
  };
  const expectFit = async () => {
    await expect
      .poll(async () => {
        const cards = await rendered();
        return (
          cards.length === (await headingCount()) &&
          cards.every((node) => node.inside)
        );
      })
      .toBe(true);
  };
  const resetAfterMoving = async () => {
    const url = page.url();
    const historyLength = await page.evaluate(() => history.length);
    const before = await camera();
    await graph.focus();
    await graph.press("+");
    await graph.press("ArrowRight");
    await expect.poll(camera).not.toBe(before);
    const moved = await camera();
    await home.click();
    await expect.poll(camera).not.toBe(moved);
    await expectFit();
    // Wait for the camera tween to finish before recording the history entry.
    await page.waitForTimeout(350);
    await expectFit();
    assert.equal(page.url(), url);
    assert.equal(await page.evaluate(() => history.length), historyLength);
  };

  const initialParams = new URLSearchParams({ related: "off" });
  if (priority) initialParams.set("priority", priority);
  await page.goto(`${graphUrl}?${initialParams}`);
  await search.fill(query);
  await expect(
    page.getByRole("heading", { name: `${query} 1 issue` }),
  ).toBeVisible();
  await expect(card(issue.id)).toBeVisible();
  await expect(promotion).toHaveCount(0);
  await resetAfterMoving();
  await card(issue.id).click();
  await expect(details).toBeVisible();
  await expect(promotion).toBeVisible();
  await resetAfterMoving();

  if (expandedQuery) {
    // An already-focused issue remains focused when the search is broadened.
    await search.fill(expandedQuery);
    await expect(search).toHaveValue(expandedQuery);
    await expect.poll(headingCount).toBeGreaterThan(1);
    await expect(promotion).toBeVisible();
    await resetAfterMoving();
    const before = await camera();
    const cards = await rendered();
    const other = cards.find(({ id }) => id !== issue.id);
    await card(other.id).click();
    await expect.poll(() => params().get("issue")).toBe(other.id);
    await card(issue.id).click();
    await expect.poll(() => params().get("issue")).toBe(issue.id);
    assert.equal(await camera(), before);
    assert.deepEqual(await rendered(), cards);
  }

  await expect.poll(() => params().get("issue")).toBe(issue.id);
  const filteredUrl = page.url();
  assert.equal(params().get("anchor"), null);
  const resultCards = await rendered();
  assert.ok(resultCards.length > 0);
  assert.ok(!resultCards.some(({ id }) => id === neighbor));
  const resultCamera = await camera();
  const detailsNode = await details.elementHandle();
  const canvasNode = await graph.elementHandle();
  await graph.evaluate((root) => {
    const view = root.closest(".kanban-graph");
    const scan = () => {
      if (!window.graphPromotionFrames) return;
      window.graphPromotionFrames.push(
        view.querySelector("h3")?.textContent ?? "",
      );
      requestAnimationFrame(scan);
    };
    window.graphPromotionFrames = [];
    requestAnimationFrame(scan);
  });
  await promotion.click();
  await expect.poll(() => params().get("anchor")).toBe(issue.id);
  await expect(card(neighbor)).toBeVisible();
  await expect(promotion).toHaveCount(0);
  await expectFit();
  await page.waitForTimeout(350);
  const relationCamera = await camera();
  assert.equal(params().get("issue"), issue.id);
  assert.equal(params().get("priority"), priority ?? null);
  assert.equal(params().get("related"), "off");
  assert.ok(await detailsNode.evaluate((node) => node.isConnected));
  assert.ok(await canvasNode.evaluate((node) => node.isConnected));
  const frames = await page.evaluate(() => {
    const frames = window.graphPromotionFrames;
    delete window.graphPromotionFrames;
    return frames;
  });
  assert.ok(
    frames.length &&
      frames.every((heading) => / [1-9]\d* issues?$/.test(heading)),
  );

  await page.goBack();
  await expect(page).toHaveURL(filteredUrl);
  await expect(search).toHaveValue(expandedQuery ?? query);
  await expect(promotion).toBeVisible();
  await expect.poll(camera).toBe(resultCamera);
  assert.deepEqual(await rendered(), resultCards);
  await page.goForward();
  await expect.poll(() => params().get("anchor")).toBe(issue.id);
  await expect.poll(camera).toBe(relationCamera);
  await expect(promotion).toHaveCount(0);

  await search.fill("LOCAL-540 nonexistent graph search qzxw");
  await expect(home).toBeDisabled();
  await expect(promotion).toHaveCount(0);
  const emptyCamera = await camera();
  const emptyUrl = page.url();
  await graph.focus();
  await graph.press("Home");
  assert.equal(await camera(), emptyCamera);
  assert.equal(page.url(), emptyUrl);

  const selection = new URLSearchParams({
    issues: issue.id,
    issue: issue.id,
    title: "AI selection",
  });
  if (savedFilter) selection.set("savedFilter", savedFilter);
  await page.goto(`${graphUrl}?${selection}`);
  await expect(
    page.getByRole("heading", { name: "AI selection 1 issue" }),
  ).toBeVisible({ timeout: 18000 });
  await expect(promotion).toBeVisible();
  await resetAfterMoving();
  await promotion.click();
  await expect.poll(() => params().get("anchor")).toBe(issue.id);
  await expect(card(neighbor)).toBeVisible();
  await expect(promotion).toHaveCount(0);
  if (savedFilter) {
    await expect(
      page.getByRole("combobox", { name: "Saved filter" }),
    ).toHaveValue(savedFilter);
    assert.equal(params().get("savedFilter"), savedFilter);
    await expect.poll(() => params().get("issue")).toBe(issue.id);
    await expect(details).toBeVisible();
  }
  await page.goBack();
  await expect(
    page.getByRole("heading", { name: "AI selection 1 issue" }),
  ).toBeVisible();
  await expect(promotion).toBeVisible();

  await page.goto(`${graphUrl}?scope=all&issue=${issue.id}`);
  await expect(details).toBeVisible({ timeout: 18000 });
  await expect(promotion).toHaveCount(0);
}

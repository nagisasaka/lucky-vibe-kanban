import { expect, test, type Page } from "@playwright/test";

async function regenerateCalls(page: Page): Promise<number> {
  return page.evaluate(
    () =>
      (
        window as Window & { __settingsFixtureCalls: string[] }
      ).__settingsFixtureCalls.filter(
        (path) => path === "/api/vector-search/regenerate",
      ).length,
  );
}

test("vector search settings cancel or regenerate and refresh progress", async ({
  page,
}) => {
  await page.goto("/?lang=en&section=vector-search");
  await page.getByRole("button", { name: "設定を開く", exact: true }).click();
  const settings = page.getByRole("dialog", { name: "Settings", exact: true });
  await expect(
    settings.getByRole("button", { name: "Vector Search" }),
  ).toHaveAttribute("aria-current", "page");
  await expect(
    settings.getByRole("combobox", { name: "Embedding Model" }),
  ).toBeDisabled({ timeout: 15000 });
  await expect(
    settings
      .getByRole("combobox", { name: "Embedding Model" })
      .locator("option"),
  ).toHaveText("IBM Granite Embedding 97M Multilingual R2");
  await expect(settings.getByText("8 of 8 issues indexed")).toBeVisible();

  const regenerate = settings.getByRole("button", { name: "Regenerate" });
  await regenerate.click();
  const dialog = page.getByRole("dialog", {
    name: "Regenerate the vector index?",
  });
  await expect(dialog).toContainText("all projects");
  await expect(dialog).toContainText(
    "Semantic search results will be incomplete",
  );
  await expect(dialog).toContainText(
    "Issue and development data will be preserved",
  );
  await expect(dialog.getByRole("button", { name: "Cancel" })).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  expect(await regenerateCalls(page)).toBe(0);

  await regenerate.click();
  await dialog.getByRole("button", { name: "Regenerate" }).click();
  await expect(settings.getByRole("progressbar")).toHaveAttribute("value", "0");
  await expect(settings.getByText("Indexing issues…")).toBeVisible();
  await expect(settings.getByText("Indexing complete.")).toBeVisible();
  await expect(settings.getByRole("progressbar")).toHaveAttribute("value", "8");
  expect(await regenerateCalls(page)).toBe(1);
});

test("vector search shows indexing and regenerate failures in mobile settings", async ({
  page,
}) => {
  await page.setViewportSize({ width: 360, height: 780 });
  await page.goto("/?section=vector-search&theme=dark&vectorIndexError=true");
  await page.getByRole("button", { name: "設定を開く", exact: true }).click();
  const settings = page.getByRole("dialog", { name: "設定", exact: true });
  await expect(settings.getByText("8件中0件を索引化")).toBeVisible();
  await expect(settings.getByRole("alert")).toContainText(
    "ベクトル索引の生成中にエラーが発生しました。",
  );
  await expect(
    settings.getByRole("combobox", { name: "Embeddingモデル" }),
  ).toBeVisible();
  await settings.getByRole("button", { name: "再生成", exact: true }).click();
  await page
    .getByRole("dialog", { name: "ベクトル索引を再生成しますか？" })
    .getByRole("button", { name: "再生成", exact: true })
    .click();
  await expect(
    settings.getByText("ベクトル索引の再生成を確認できませんでした。", {
      exact: false,
    }),
  ).toBeVisible();
  expect(await regenerateCalls(page)).toBe(1);
});

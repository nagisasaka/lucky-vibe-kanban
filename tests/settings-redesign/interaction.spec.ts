import { expect, test } from "@playwright/test";

test("members cannot open the editor via direct selection", async ({
  page,
}) => {
  await page.goto("/?role=member&section=interaction-editor");
  await page.getByText("設定を開く", { exact: true }).click();
  await expect(page.getByRole("navigation")).toBeVisible();
  await expect(page.getByText("Interaction Editor")).toHaveCount(0);
  expect(
    await page.evaluate(
      () =>
        (window as Window & { __settingsFixtureCalls: string[] })
          .__settingsFixtureCalls,
    ),
  ).not.toContain("/api/interaction-settings");
});

for (const [width, theme] of [
  [1280, "light"],
  [360, "dark"],
] as const) {
  test(`administrator edits and previews a partial CSV at ${width}px`, async ({
    page,
  }, info) => {
    await page.setViewportSize({ width, height: 850 });
    const entries = [
      { function: "get_run", timing: "before", standard: "", content: null },
      {
        function: "get_run",
        timing: "after",
        standard: "Check other work.",
        content: null,
      },
      {
        function: "get_run_result",
        timing: "before",
        standard: "",
        content: null,
      },
      {
        function: "get_run_result",
        timing: "after",
        standard: "Review the result. ".repeat(400),
        content: null,
      },
    ];
    const writes: unknown[] = [];
    await page.route("**/api/interaction-settings", async (route) => {
      if (route.request().method() === "PUT") {
        const patch = route.request().postDataJSON();
        writes.push(patch);
        for (const edit of patch.changes)
          Object.assign(
            entries.find(
              (e) => e.function === edit.function && e.timing === edit.timing,
            )!,
            edit,
          );
      }
      await route.fulfill({ json: { revision: writes.length, entries } });
    });
    await page.goto(`/?auth=local&lang=en&theme=${theme}`);
    await page.getByText("設定を開く", { exact: true }).click();
    await page
      .getByRole("navigation")
      .getByText("Interaction Editor", { exact: true })
      .click();
    const text = page.locator("textarea");
    await expect(text.nth(1)).toHaveValue("Check other work.");
    const save = page.getByRole("button", { name: "Save", exact: true });
    await text.first().fill("Pre A");
    await page
      .getByRole("button", { name: "Disable", exact: true })
      .last()
      .click();
    await save.click();
    await expect(page.getByText("Instructions saved.")).toBeVisible();
    expect(writes[0]).toEqual({
      revision: 0,
      changes: [
        { function: "get_run", timing: "before", content: "Pre A" },
        { function: "get_run", timing: "after", content: "" },
      ],
    });
    await page.locator("#interaction-function").click();
    await page.getByRole("menuitem", { name: "get_run_result" }).click();
    await expect(text.nth(1)).toHaveValue(entries[3].standard);
    await page.screenshot({ path: info.outputPath("editor.png") });

    const upload = page.locator("input[type=file]");
    const csv = (rows: string) =>
      upload.setInputFiles({
        name: "import.csv",
        mimeType: "text/csv",
        buffer: Buffer.from("function,timing,mode,content\r\n" + rows),
      });
    await csv("get_auto_merge_context,before,disabled,");
    await expect(page.getByRole("alert")).toContainText(
      "unavailable MCP function",
    );
    await csv(
      'get_run,after,default,\r\nget_run_result,after,override,"use, ""this""\r\n続き"',
    );
    await expect(page.getByText(/Review the changes/)).toBeVisible();
    await expect(page.getByText("Current · Disabled")).toBeVisible();
    await expect(page.getByText("After saving · Override")).toBeVisible();
    expect(writes).toHaveLength(1);
    await page.screenshot({ path: info.outputPath("preview.png") });
    expect(
      await page
        .getByRole("dialog")
        .evaluate((el) => el.scrollWidth <= el.clientWidth),
    ).toBe(true);
    await save.click();
    await expect(page.getByText("Instructions saved.")).toBeVisible();
    expect(writes[1]).toEqual({
      revision: 1,
      changes: [
        { function: "get_run", timing: "after", content: null },
        {
          function: "get_run_result",
          timing: "after",
          content: 'use, "this"\r\n続き',
        },
      ],
    });
    const downloaded = page.waitForEvent("download");
    await page.getByRole("button", { name: "Export CSV" }).click();
    const file = await downloaded;
    const output = await (await file.createReadStream()).toArray();
    const contents = Buffer.concat(output).toString();
    expect(contents).toContain('"get_run","before","override","Pre A"');
    expect(contents).toContain(
      '"get_run_result","after","override","use, ""this""\r\n続き"',
    );
  });
}

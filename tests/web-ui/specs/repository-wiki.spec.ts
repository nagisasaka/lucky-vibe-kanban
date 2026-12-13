import { expect, test, type Page } from "@playwright/test";

async function fixture(page: Page) {
  const state = {
    documentation_mode: "openwiki",
    status: "available",
    wiki_exists: true,
    target_branch: "main",
    output_language: "en",
    active_run_id: null as string | null,
    file_operation: null,
    maintenance_workspace_id: null,
    coding_errors: [],
  };
  const files = {
    repository_id: "wiki-fixture",
    branch: "main",
    source: "a".repeat(40),
    files: [
      {
        path: ".openwikiignore",
        content: "# existing exclusions",
        default_content: "",
        exists: true,
      },
    ],
  };
  const mutations: Array<{ path: string; body: Record<string, string> }> = [];
  let fail = false;
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (request.method() === "GET" && path.includes("/utilities/wiki")) {
      await route.fulfill({
        json: {
          success: true,
          data: {
            workspace_id: "wiki-project",
            repo_id: "wiki-fixture",
            repo_name: "fixture",
            repo_display_name: "Fixture",
            source: "main_repository",
            source_links: [],
            wiki: {
              exists: state.wiki_exists,
              config: null,
              index: state.wiki_exists
                ? {
                    path: "index.md",
                    metadata: null,
                    content: "Published Wiki",
                  }
                : null,
              pages: [],
            },
          },
        },
      });
      return;
    }
    if (request.method() === "GET") {
      await route.fulfill({
        json: { success: true, data: path.endsWith("/files") ? files : state },
      });
      return;
    }
    const body = request.postDataJSON();
    mutations.push({ path, body });
    if (fail) {
      await route.fulfill({
        status: 409,
        json: { success: false, message: "Fixture source conflict" },
      });
      return;
    }
    if (path.endsWith("/files")) {
      const file = files.files.find((file) => file.path === body.path)!;
      file.content = body.content;
      file.exists = true;
      files.source = "b".repeat(40);
    } else if (path.endsWith("/memory")) {
      state.documentation_mode = body.documentation_mode;
      state.status =
        body.documentation_mode === "openwiki" ? "available" : "disabled";
    } else if (path.endsWith("/delete")) {
      state.wiki_exists = false;
      state.status = "uninitialized";
    } else if (path.endsWith("/rebuild")) {
      state.status = "initializing";
      state.active_run_id = "running-fixture";
    }
    await route.fulfill({
      json: { success: true, data: path.endsWith("/files") ? files : state },
    });
  });
  await page.goto("/?mode=repository-wiki");
  await page.evaluate(() =>
    (
      window as unknown as { __setUiLanguage: (s: string) => Promise<void> }
    ).__setUiLanguage("en"),
  );
  await expect(page.getByLabel(".openwikiignore", { exact: true })).toHaveValue(
    "# existing exclusions",
  );
  return {
    mutations,
    changeMode: async (mode: "general" | "disabled", branch = "main") => {
      state.documentation_mode = mode;
      state.status = "disabled";
      state.target_branch = branch;
      files.branch = branch;
      await page.clock.fastForward(16_000);
      await expect(
        page.locator("#documentation-mode-wiki-fixture"),
      ).toContainText(
        mode === "general" ? "General documentation" : "Disabled",
      );
    },
    fail: () => {
      fail = true;
    },
    succeed: () => {
      fail = false;
    },
  };
}

test("saves all three documentation modes without launching maintenance", async ({
  page,
}) => {
  const { mutations } = await fixture(page);
  const mode = page.locator("#documentation-mode-wiki-fixture");
  for (const [label, value] of [
    ["General documentation", "general"],
    ["Disabled", "disabled"],
    ["OpenWiki", "openwiki"],
  ]) {
    await mode.click();
    await page.getByRole("menuitem", { name: label, exact: true }).click();
    await expect(mode).toContainText(label);
    await page
      .getByRole("button", { name: "Save settings", exact: true })
      .first()
      .click();
    await expect
      .poll(() => mutations.at(-1)?.body.documentation_mode)
      .toBe(value);
    await expect(mode).toBeEnabled();
    await expect(
      page.getByRole("button", { name: "Sync Wiki", exact: true }),
    ).toHaveCount(value === "openwiki" ? 1 : 0);
  }
  expect(mutations.map(({ body }) => body)).toEqual([
    { documentation_mode: "general" },
    { documentation_mode: "disabled" },
    {
      documentation_mode: "openwiki",
      target_branch: "main",
      output_language: "en",
    },
  ]);
});

test("saves only exclusion rules and leaves Git instructions unmanaged", async ({
  page,
}) => {
  const { mutations } = await fixture(page);
  await expect(
    page.getByLabel("openwiki/INSTRUCTIONS.md", { exact: true }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Import contents" }),
  ).toHaveCount(0);
  expect(mutations).toEqual([]);
  await page
    .getByRole("button", { name: "Restore LVK default in editor", exact: true })
    .click();
  const ignore = page.getByLabel(".openwikiignore", { exact: true });
  await expect(ignore).toHaveValue("");
  await ignore.fill("# comment\nprivate/");
  await page
    .getByRole("button", { name: "Save settings", exact: true })
    .nth(1)
    .click();
  await expect.poll(() => mutations.length).toBe(1);
  expect(mutations[0].body).toMatchObject({
    path: ".openwikiignore",
    content: "# comment\nprivate/",
    source: "a".repeat(40),
  });
  expect(mutations.every((m) => m.path.endsWith("/files"))).toBe(true);
});

for (const mode of ["general", "disabled"] as const) {
  test(`preserves a draft and explicit deletion after switching externally to ${mode}`, async ({
    page,
  }) => {
    await page.clock.install();
    const api = await fixture(page);
    const selector = page.locator("#documentation-mode-wiki-fixture");
    const draft = page.getByLabel(".openwikiignore", { exact: true });
    await page.getByRole("button", { name: "Edit", exact: true }).click();
    await draft.fill("private/");
    await expect(selector).toBeDisabled();

    await api.changeMode(mode);
    await expect(draft).toHaveValue("private/");
    await expect(selector).toBeDisabled();
    await expect(
      page.getByRole("button", { name: "Rebuild using existing Wiki" }),
    ).toHaveCount(0);
    const remove = page.getByRole("button", { name: "Delete generated Wiki" });
    await page
      .getByLabel("Type fixture/openwiki exactly to delete")
      .fill("fixture/openwiki");
    await expect(remove).toBeDisabled();

    if (mode === "general") {
      const save = page
        .getByRole("button", { name: "Save settings", exact: true })
        .nth(1);
      api.fail();
      await save.click();
      await expect(page.getByRole("alert")).toContainText(
        "Fixture source conflict",
      );
      await expect(draft).toHaveValue("private/");
      await expect(selector).toBeDisabled();
      api.succeed();
      await save.click();
    } else {
      await page.getByRole("button", { name: "Discard", exact: true }).click();
    }
    await expect(selector).toBeEnabled();
    await expect(draft).toHaveCount(0);
    await remove.click();
    await expect(remove).toHaveCount(0);
    expect(api.mutations.map(({ path }) => path.split("/").at(-1))).toEqual(
      mode === "general" ? ["files", "files", "delete"] : ["delete"],
    );
    if (mode === "general") {
      expect(api.mutations[1].body).toMatchObject({
        path: ".openwikiignore",
        content: "private/",
      });
    }
    expect(api.mutations.at(-1)?.body.source).toBe(
      (mode === "general" ? "b" : "a").repeat(40),
    );
  });
}

test("a simultaneous branch change cannot retarget a draft", async ({
  page,
}) => {
  await page.clock.install();
  const api = await fixture(page);
  await page.getByRole("button", { name: "Edit", exact: true }).click();
  const draft = page.getByLabel(".openwikiignore", { exact: true });
  await draft.fill("main-only/");
  await api.changeMode("general", "other");
  await expect(draft).toHaveValue("main-only/");
  await expect(
    page.getByRole("button", { name: "Save settings", exact: true }).nth(1),
  ).toBeDisabled();
  await page.getByRole("button", { name: "Discard", exact: true }).click();
  await expect(page.locator("#documentation-mode-wiki-fixture")).toBeEnabled();
  expect(api.mutations).toEqual([]);
});

test("deletion requires full target and preserves published state on conflict", async ({
  page,
}) => {
  const api = await fixture(page);
  const button = page.getByRole("button", {
    name: "Delete generated Wiki",
    exact: true,
  });
  await expect(button).toBeDisabled();
  const confirmation = page.getByLabel(
    "Type fixture/openwiki exactly to delete",
  );
  await confirmation.fill("other/openwiki");
  await expect(button).toBeDisabled();
  await confirmation.fill("fixture/openwiki");
  api.fail();
  await button.click();
  await expect(page.getByRole("alert")).toContainText(
    "Fixture source conflict",
  );
  await expect(button).toBeVisible();
  api.succeed();
  await button.click();
  await expect(
    page.getByRole("button", { name: "Initialize Wiki", exact: true }),
  ).toBeVisible();
  await expect(page.getByTestId("canonical-wiki-state")).toHaveText(
    "uninitialized",
  );
  expect(api.mutations.every((m) => m.path.endsWith("/delete"))).toBe(true);
  await page
    .getByRole("button", { name: "Initialize Wiki", exact: true })
    .click();
  await expect.poll(() => api.mutations.at(-1)?.path).toContain("/sync");
  expect(api.mutations.at(-1)?.body.initialize).toBe(true);
});

test("rebuild uses saved source and remains a running operation until publication", async ({
  page,
}) => {
  const api = await fixture(page);
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  await page
    .getByLabel(".openwikiignore", { exact: true })
    .fill("unsaved exclusions");
  const button = page.getByRole("button", {
    name: "Rebuild using existing Wiki",
    exact: true,
  });
  await expect(button).toBeDisabled();
  await page
    .getByLabel(".openwikiignore", { exact: true })
    .fill("# existing exclusions");
  api.fail();
  await button.click();
  await expect(page.getByRole("alert")).toContainText(
    "Fixture source conflict",
  );
  await expect(button).toBeVisible();
  api.succeed();
  await button.click();
  await expect(page.getByRole("status").first()).toContainText("Initializing");
  await expect(button).toBeDisabled();
  await expect(page.getByTestId("canonical-wiki-state")).toHaveText(
    "published",
  );
  expect(api.mutations[1].body).toMatchObject({
    branch: "main",
    source: "a".repeat(40),
  });
  await expect(
    page.getByText("The current Wiki stays published", { exact: false }),
  ).toBeVisible();
});

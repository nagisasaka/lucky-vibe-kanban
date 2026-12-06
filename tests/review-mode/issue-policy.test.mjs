import assert from "node:assert/strict";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { chromium, expect } from "@playwright/test";
import { build } from "../build-fixture.mjs";

const root = fileURLToPath(new URL("../../", import.meta.url));

test("an unresolved linked Issue policy blocks sending until synchronization recovers", async () => {
  const result = await build({
    entryPoints: [`${root}tests/review-mode/issue-policy.fixture.tsx`],
    bundle: true,
    write: false,
    format: "iife",
    jsx: "automatic",
    alias: { "@": `${root}packages/web-core/src`, shared: `${root}shared` },
    nodePaths: [`${root}packages/web-core/node_modules`],
    plugins: [
      {
        name: "fixture-transport",
        setup(builder) {
          builder.onResolve({ filter: /\/remoteApi$/ }, () => ({
            path: "remoteApi",
            namespace: "fixture",
          }));
          builder.onLoad({ filter: /.*/, namespace: "fixture" }, () => ({
            contents:
              "export const makeRequest = (path, options) => fetch(path, options);",
          }));
        },
      },
    ],
  });

  const browser = await chromium.launch({ args: ["--no-sandbox"] });
  try {
    const page = await browser.newPage();
    await page.clock.install();
    let snapshot = "error";
    const requests = new Set();
    await page.route("http://policy.test/**", (route) => {
      const url = new URL(route.request().url());
      if (url.pathname === "/") {
        return route.fulfill({
          contentType: "text/html",
          body: '<div id="root"></div>',
        });
      }
      const id = url.searchParams.get("selected_issue_id");
      requests.add(id);
      assert.equal(url.searchParams.get("scope"), "selected");
      if (id === "review" && snapshot === "error") {
        return route.fulfill({ status: 503, json: { message: "offline" } });
      }
      return route.fulfill({
        json: {
          issues:
            id === "review" && snapshot === "empty"
              ? []
              : [{ id, review_only: id === "review" }],
        },
      });
    });
    await page.goto("http://policy.test/");
    await page.addScriptTag({ content: result.outputFiles[0].text });
    const existing = page.getByRole("region", { name: "Existing Session" });
    await expect(existing.getByLabel("Issue policy")).toHaveText("Unavailable");
    await expect(existing.getByRole("button", { name: "Send" })).toBeDisabled();
    await expect(
      existing.getByRole("button", { name: "Queue" }),
    ).toBeDisabled();
    await expect(existing.getByRole("button", { name: "Steer" })).toBeEnabled();

    for (const name of ["Normal Issue", "Orphan Workspace"]) {
      const composer = page.getByRole("region", { name });
      await expect(composer.getByLabel("Mode")).toHaveText("code");
      await expect(
        composer.getByRole("button", { name: "Send" }),
      ).toBeEnabled();
    }

    snapshot = "empty";
    const emptyResponse = page.waitForResponse(
      (response) =>
        response.url().includes("selected_issue_id=review") && response.ok(),
    );
    await page.clock.fastForward(31_000);
    await emptyResponse;
    await expect(existing.getByLabel("Issue policy")).toHaveText("Unavailable");
    await expect(existing.getByRole("button", { name: "Send" })).toBeDisabled();

    snapshot = "review";
    await page.clock.fastForward(31_000);
    await expect(existing.getByLabel("Mode")).toHaveText("review");
    await expect(existing.getByRole("button", { name: "Send" })).toBeEnabled();
    await expect(existing.getByRole("button", { name: "Queue" })).toBeEnabled();
    assert.deepEqual(requests, new Set(["normal", "review"]));
  } finally {
    await browser.close();
  }
});

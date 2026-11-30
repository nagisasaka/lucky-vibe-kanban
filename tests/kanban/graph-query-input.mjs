import { expect } from "@playwright/test";

export async function verifyGraphQueryInput(page, graphUrl, issue) {
  const search = page.getByPlaceholder("Search issues...");
  const digits = String(issue.issue_number);
  const [first, ...rest] = digits;
  await page.goto(graphUrl, { waitUntil: "domcontentloaded" });
  await search.click();
  await page.keyboard.press(first);
  await expect(search).toHaveValue(first);
  for (const digit of rest) await page.keyboard.press(digit);
  await expect(search).toHaveValue(digits);
  await expect(
    page.locator(`.react-flow__node[data-id="${issue.id}"] button:enabled`),
  ).toBeVisible({ timeout: 15000 });

  await page.goBack();
  await expect(search).toHaveValue("");
  await page.goForward();
  await expect(search).toHaveValue(digits);
  await page.reload({ waitUntil: "domcontentloaded" });
  await expect(search).toHaveValue(digits, { timeout: 15000 });
  await page.goto(`${graphUrl}?q=${digits}`, { waitUntil: "domcontentloaded" });
  await expect(search).toHaveValue(digits, { timeout: 15000 });

  await search.click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.press("Shift+Quote");
  await page.keyboard.press(first);
  await page.keyboard.press("Shift+Quote");
  await expect(search).toHaveValue(`"${first}"`);
  await page.reload({ waitUntil: "domcontentloaded" });
  await expect(search).toHaveValue(`"${first}"`, { timeout: 15000 });

  await search.click();
  await page.keyboard.press("ControlOrMeta+a");
  const ime = await page.context().newCDPSession(page);
  try {
    await ime.send("Input.imeSetComposition", {
      text: "３",
      selectionStart: 1,
      selectionEnd: 1,
    });
    await expect(search).toHaveValue("３");
    await ime.send("Input.imeSetComposition", {
      text: "３３２",
      selectionStart: 3,
      selectionEnd: 3,
    });
    await expect(search).toHaveValue("３３２");
    await ime.send("Input.insertText", { text: "３３２" });
  } finally {
    await ime.detach();
  }
  await page.reload({ waitUntil: "domcontentloaded" });
  await expect(search).toHaveValue("３３２", { timeout: 15000 });
}

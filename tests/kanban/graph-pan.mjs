import assert from "node:assert/strict";
import { expect } from "@playwright/test";

function median(times) {
  return [...times].sort((a, b) => a - b)[Math.floor(times.length / 2)];
}

export async function measureGraphPan(page, reset, threshold, expected) {
  const edges = page.locator(".react-flow__edge:not(.graph-hidden)");
  const inferred = page.locator(
    ".react-flow__edge.graph-similarity:not(.graph-hidden)",
  );
  const pane = page.locator(".react-flow__pane");
  const viewport = page.locator(".react-flow__viewport");
  const readTransform = () =>
    viewport.evaluate((element) => {
      const { a, e, f } = new DOMMatrixReadOnly(
        getComputedStyle(element).transform,
      );
      return { scale: a, x: e, y: f };
    });
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("Performance.enable");
  const metrics = async () =>
    Object.fromEntries(
      (await cdp.send("Performance.getMetrics")).metrics.map(
        ({ name, value }) => [name, value],
      ),
    );
  const counts = async () => [await edges.count(), await inferred.count()];
  const runs = [];
  const drag = async (profileOnly = false) => {
    await reset.click();
    await expect(edges).toHaveCount(expected.total);
    await expect(inferred).toHaveCount(expected.inferred);
    const before = await readTransform();
    // Find background between the date axis and the first reset-view cards.
    const startPoint = await pane.evaluate((element) => {
      const box = element.getBoundingClientRect();
      for (const dx of [0.5, 0.35, 0.65]) {
        const x = box.x + box.width * dx;
        for (const dy of [32, 40, 48]) {
          const y = box.y + dy;
          if (document.elementFromPoint(x, y) === element) return { x, y };
        }
      }
    });
    assert.ok(startPoint, "Expected background below the date axis");
    const { x, y } = startPoint;
    await page.mouse.move(x, y);
    await page.mouse.down();
    const times = [];
    const measuredCounts = [];
    const start = await metrics();
    try {
      for (let i = 0; i < (profileOnly ? 60 : 20); i++) {
        const dx = i % 2 ? 12 : -12;
        const began = performance.now();
        await page.mouse.move(x + dx, y + 8);
        if (profileOnly) {
          await page.evaluate(() => new Promise(requestAnimationFrame));
          continue;
        }
        await expect
          .poll(async () => (await readTransform()).x)
          .toBeCloseTo(before.x + dx, 1);
        await page.evaluate(() => new Promise(requestAnimationFrame));
        times.push(performance.now() - began);
        measuredCounts.push(await counts());
      }
    } finally {
      await page.mouse.up();
    }
    const end = await metrics();
    const after = await readTransform();
    assert.ok(Math.abs(after.x - before.x - 12) < 0.1);
    assert.ok(Math.abs(after.y - before.y - 8) < 0.1);
    assert.equal(after.scale, before.scale);
    for (const count of measuredCounts)
      assert.deepEqual(count, [expected.total, expected.inferred]);
    return {
      medianMs: median(times),
      times,
      scriptMs: (end.ScriptDuration - start.ScriptDuration) * 1000,
      layoutMs: (end.LayoutDuration - start.LayoutDuration) * 1000,
      styleMs: (end.RecalcStyleDuration - start.RecalcStyleDuration) * 1000,
    };
  };
  try {
    for (let i = 0; i < 3; i++) runs.push(await drag());
    let profile;
    if (process.env.LVK_GRAPH_CPU_PROFILE && threshold === "default") {
      await cdp.send("Profiler.enable");
      await cdp.send("Profiler.start");
      await drag(true);
      ({ profile } = await cdp.send("Profiler.stop"));
    }
    return {
      expected,
      runs,
      medianMs: median(runs.map(({ medianMs }) => medianMs)),
      profile,
    };
  } finally {
    await cdp.detach();
  }
}

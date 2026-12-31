import { test } from "node:test";
import assert from "node:assert/strict";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { LiteParse } from "@llamaindex/liteparse";

const fixture = resolve(dirname(fileURLToPath(import.meta.url)), "../../../integration_tests_data/sample.pdf");

test("raw screenshots carry their pixel layout", async () => {
  const parser = new LiteParse({
    ocrEnabled: false,
    quiet: true,
    extractScreenshots: true,
    screenshotFormat: "raw",
  });
  assert.equal(parser.getConfig().screenshotFormat, "raw");
  for (const shots of [await parser.screenshot(fixture), (await parser.parse(fixture)).screenshots]) {
    assert.ok(shots.length > 0);
    for (const shot of shots) {
      assert.equal(shot.pixelFormat, "rgba8");
      assert.equal(shot.stride, shot.width * 4);
      assert.equal(shot.imageBuffer.length, shot.stride * shot.height);
      assert.deepEqual([...shot.imageBuffer.subarray(0, 4)], [255, 255, 255, 255]);
    }
  }
});

test("screenshots default to PNG", async () => {
  const parser = new LiteParse({ ocrEnabled: false, quiet: true });
  assert.equal(parser.getConfig().screenshotFormat, "png");
  const [shot] = await parser.screenshot(fixture);
  assert.equal(shot.imageBuffer.subarray(1, 4).toString(), "PNG");
  assert.equal(shot.stride, undefined);
  assert.equal(shot.pixelFormat, undefined);
});

test("an unknown screenshot format is rejected", () => {
  assert.throws(() => new LiteParse({ screenshotFormat: "bmp" }), /unknown screenshot format/);
});

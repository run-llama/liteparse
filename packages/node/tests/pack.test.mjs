// The published npm tarball must carry the licence text. package.json lists
// "LICENSE" under "files", but the file lives at the repo root, so it is copied
// in by the prepack script (scripts/copy-license.mjs).

import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync, rmSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const packageDir = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = resolve(packageDir, "..", "..");

test("npm pack includes the repository LICENSE", () => {
  // Start from a clean package dir so the test exercises the prepack step.
  rmSync(join(packageDir, "LICENSE"), { force: true });
  try {
    const out = execFileSync("npm", ["pack", "--dry-run", "--json", "--silent"], {
      cwd: packageDir,
      encoding: "utf8",
      shell: process.platform === "win32",
    });
    const [{ files }] = JSON.parse(out);
    const paths = files.map((f) => f.path);
    assert.ok(paths.includes("LICENSE"), `LICENSE missing from npm pack: ${paths.join(", ")}`);
    assert.equal(
      readFileSync(join(packageDir, "LICENSE"), "utf8"),
      readFileSync(join(repoRoot, "LICENSE"), "utf8")
    );
  } finally {
    rmSync(join(packageDir, "LICENSE"), { force: true });
  }
});

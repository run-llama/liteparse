// `models list` model-directory selection: the global --model-dir flag,
// LITEPARSE_MODEL_DIR, and the flag's precedence over the environment.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const packageDir = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const cliPath = join(packageDir, "dist", "cli.js");

function runCli(args, env = {}) {
  const childEnv = { ...process.env, ...env };
  if (!("LITEPARSE_MODEL_DIR" in env)) delete childEnv.LITEPARSE_MODEL_DIR;
  return spawnSync(process.execPath, [cliPath, ...args], {
    encoding: "utf8",
    env: childEnv,
    timeout: 30_000,
  });
}

function withModelDirs(fn) {
  const dir = mkdtempSync(join(tmpdir(), "liteparse-model-dir-"));
  try {
    return fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

function fakeInstall(root) {
  mkdirSync(join(root, "ocria-nano"), { recursive: true });
}

function assertListsInstall(result, root) {
  assert.equal(result.status, 0, result.stderr);
  assert.ok(result.stdout.includes(join(root, "ocria-nano")), result.stdout);
}

test("models list uses the global --model-dir flag", () => {
  withModelDirs((dir) => {
    const custom = join(dir, "portable-models");
    fakeInstall(custom);

    const result = runCli(["models", "list", "--model-dir", custom]);
    assertListsInstall(result, custom);
  });
});

test("models list uses LITEPARSE_MODEL_DIR", () => {
  withModelDirs((dir) => {
    const custom = join(dir, "env-models");
    fakeInstall(custom);

    const result = runCli(["models", "list"], { LITEPARSE_MODEL_DIR: custom });
    assertListsInstall(result, custom);
  });
});

test("--model-dir takes precedence over LITEPARSE_MODEL_DIR", () => {
  withModelDirs((dir) => {
    const envDir = join(dir, "env-models");
    const flagDir = join(dir, "flag-models");
    fakeInstall(envDir);
    fakeInstall(flagDir);

    const result = runCli(["models", "list", "--model-dir", flagDir], {
      LITEPARSE_MODEL_DIR: envDir,
    });
    assertListsInstall(result, flagDir);
    assert.equal(result.stdout.includes(envDir), false, result.stdout);
  });
});

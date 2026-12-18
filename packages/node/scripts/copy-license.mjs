// Copy the repository's LICENSE into this package before `npm pack` /
// `npm publish`. package.json lists "LICENSE" under "files", but the file only
// exists at the repo root, so without this step the published npm
// tarball ships with no licence text.
import { copyFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const packageDir = resolve(dirname(fileURLToPath(import.meta.url)), "..");
copyFileSync(join(packageDir, "..", "..", "LICENSE"), join(packageDir, "LICENSE"));

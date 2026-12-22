import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { join } from "node:path";
import { test } from "node:test";

const root = fileURLToPath(new URL("../", import.meta.url));

test("runtime budget and exact pins", () => {
  const pkg = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));
  assert.ok(Object.keys(pkg.dependencies).length <= 2);
  assert.equal(pkg.dependencies["qrcode-generator"], "2.0.4");
  assert.equal(pkg.devDependencies.esbuild, "0.28.2");
  assert.match(pkg.devDependencies.typescript, /^6\.\d+\.\d+$/);
  for (const version of Object.values(pkg.dependencies)) assert.match(String(version), /^\d+\.\d+\.\d+$/);
});

test("wallet SDK references stay inside wallets", () => {
  function inspect(dir: string) {
    for (const file of readdirSync(dir, { withFileTypes: true })) {
      if (["node_modules", ".check"].includes(file.name)) continue;
      if (dir === root && file.name === "wallets") continue;
      const path = join(dir, file.name);
      if (file.isDirectory()) inspect(path);
      else if (file.isFile()) assert.ok(!readFileSync(path, "utf8").includes("@" + "noir-wallet"), path);
    }
  }
  inspect(root);
});

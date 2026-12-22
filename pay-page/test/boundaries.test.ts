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

test("the hosted page uses local scripts and styles under a restrictive CSP", () => {
  const page = readFileSync(join(root, "hosted", "index.html"), "utf8");
  assert.match(page, /http-equiv="Content-Security-Policy"/);
  assert.doesNotMatch(page, /<meta\b[^>]*frame-ancestors/i);
  for (const directive of ["default-src 'none'", "script-src 'self'", "style-src 'self'", "base-uri 'none'"]) {
    assert.ok(page.includes(directive), directive);
  }
  assert.doesNotMatch(page, /unsafe-inline|unsafe-eval|\son\w+=|<style\b|\sstyle=|(?:src|href)="(?:https?:)?\/\//i);
  assert.match(page, /<script type="module" src="\.\/assets\/main\.js"><\/script>/);
  for (const dir of ["ui", "hosted", "core", "wallets"]) {
    for (const name of readdirSync(join(root, dir)).filter(name => name.endsWith(".ts"))) {
      const path = join(root, dir, name);
      assert.doesNotMatch(readFileSync(path, "utf8"), /\b(?:innerHTML|outerHTML|insertAdjacentHTML|eval)\b/, path);
    }
  }
});

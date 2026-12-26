import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { join, resolve, sep } from "node:path";
import { test } from "node:test";
import ts from "typescript";
import table from "../../spec/vectors/states.json" with { type: "json" };
import { bundles, buildPage } from "../build.mjs";
import { registry } from "../core/registry.ts";
import { sampleAddress } from "../hosted/fake-source.ts";

const root = fileURLToPath(new URL("../", import.meta.url));

test("ReviewReason has exactly the reasons in the shared table", () => {
  const path = join(root, "core/invoice.ts");
  const program = ts.createProgram([path], { noLib: true, noResolve: true });
  const alias = program.getSourceFile(path)!.statements.find(node =>
    ts.isTypeAliasDeclaration(node) && node.name.text === "ReviewReason");
  assert.ok(alias);
  const reasons = program.getTypeChecker().getTypeAtLocation(alias);
  assert.ok(reasons.isUnion());
  assert.deepEqual(reasons.types.map(type => {
    assert.ok(type.isStringLiteral());
    return type.value;
  }).sort(), [...table.review_reasons].sort());
});

test("runtime budget and exact pins", () => {
  const pkg = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));
  assert.ok(Object.keys(pkg.dependencies).length <= 2);
  assert.equal(pkg.dependencies["qrcode-generator"], "2.0.4");
  assert.equal(pkg.devDependencies.esbuild, "0.28.2");
  assert.equal(pkg.devDependencies.typescript, "6.0.3");
  assert.equal(pkg.devDependencies.jsqr, "1.4.0");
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

function moduleSpecifier(node: ts.Node) {
  if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) return node.moduleSpecifier;
  if (ts.isCallExpression(node) && node.expression.kind === ts.SyntaxKind.ImportKeyword) return node.arguments[0];
  if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument)) return node.argument.literal;
  if (ts.isExternalModuleReference(node)) return node.expression;
}

test("page code imports wallets only through the entry and interface", () => {
  const wallets = join(root, "wallets") + sep;
  const allowed = [join(wallets, "index.ts"), join(wallets, "types.ts")];
  const options = { moduleResolution: ts.ModuleResolutionKind.Bundler };
  const files = ts.sys.readDirectory(root, [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"],
    ["node_modules", ".check", "wallets", "test"]);
  for (const file of files) {
    const source = ts.createSourceFile(file, readFileSync(file, "utf8"), ts.ScriptTarget.Latest);
    function visit(node: ts.Node) {
      const specifier = moduleSpecifier(node);
      if (specifier && ts.isStringLiteralLike(specifier)) {
        const name = specifier.text.split(/[?#]/, 1)[0];
        const { resolvedModule } = ts.resolveModuleName(name, file, options, ts.sys);
        if (resolvedModule) {
          const target = resolve(resolvedModule.resolvedFileName);
          if (target.startsWith(wallets)) assert.ok(allowed.includes(target), `${file} imports ${specifier.text}`);
        }
      }
      ts.forEachChild(node, visit);
    }
    visit(source);
  }
});

test("the hosted page uses local scripts and styles under a restrictive CSP", () => {
  for (const name of ["demo.html", "index.html", "production.html"]) {
    const page = readFileSync(join(root, "hosted", name), "utf8");
    assert.match(page, /http-equiv="Content-Security-Policy"/);
    assert.doesNotMatch(page, /<meta\b[^>]*frame-ancestors/i);
    for (const directive of ["default-src 'none'", "script-src 'self'", "style-src 'self'", "base-uri 'none'"]) {
      assert.ok(page.includes(directive), directive);
    }
    assert.doesNotMatch(page, /unsafe-inline|unsafe-eval|\son\w+=|<style\b|\sstyle=|(?:src|href)="(?:https?:)?\/\//i);
    const entry = name === "demo.html" ? "main" : "production";
    assert.deepEqual(page.match(/<script\b[^>]*>/gi), [`<script type="module" src="./assets/${entry}.js">`]);
  }
  for (const dir of ["ui", "hosted", "core", "wallets"]) {
    for (const name of readdirSync(join(root, dir)).filter(name => name.endsWith(".ts"))) {
      const path = join(root, dir, name);
      assert.doesNotMatch(readFileSync(path, "utf8"), /\b(?:innerHTML|outerHTML|insertAdjacentHTML|eval)\b/, path);
    }
  }
});

test("Node 24 and registry integrity are pinned for clean installs", () => {
  const pkg = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));
  assert.equal(pkg.engines?.node, ">=24");
  const { packages } = JSON.parse(readFileSync(join(root, "package-lock.json"), "utf8"));
  for (const name of [...Object.keys(pkg.dependencies), ...Object.keys(pkg.devDependencies)]) {
    assert.ok(packages["node_modules/" + name], name);
  }
  for (const [path, entry] of Object.entries(packages)) {
    if (!path) continue; // Local project
    assert.equal(new URL(entry.resolved).origin, "https://registry.npmjs.org", path);
    assert.match(entry.integrity, /^sha512-[A-Za-z0-9+/]{86}==$/, path);
  }
});

function checkLicenses(packages: Record<string, { license?: unknown }>) {
  const allowed = ["MIT", "Apache-2.0"];
  for (const [path, { license }] of Object.entries(packages)) {
    if (!path) continue; // Local project
    assert.ok(typeof license === "string" && allowed.includes(license),
      `${path} has missing or unsupported license ${JSON.stringify(license)}`);
  }
}

test("all locked dependencies declare an allowed license", () => {
  checkLicenses(JSON.parse(readFileSync(join(root, "package-lock.json"), "utf8")).packages);
});

test("the license check requires a single allowed string", () => {
  const adapter = "node_modules/@rhea-finance/zcash-wallet-adapter";
  assert.throws(() => checkLicenses({ [adapter]: {} }), /@rhea-finance/);
  for (const license of ["Unknown", ["MIT"], { type: "MIT" }]) {
    assert.throws(() => checkLicenses({ "node_modules/example": { license } }), /unsupported license/);
  }
  checkLicenses({ "node_modules/example": { license: "MIT" } });
});

test("Vercel covers every hosted path with the page policy and framing protections", async () => {
  const config = JSON.parse(readFileSync(join(root, "vercel.json"), "utf8"));
  assert.equal(config.outputDirectory, "dist");
  const rule = config.headers.find(rule => rule.source === "/(.*)");
  const headers = Object.fromEntries(rule.headers.map(({ key, value }) => [key, value]));
  const fixed = "script-src 'self'; style-src 'self'; img-src 'self'; base-uri 'none'; form-action 'none'; object-src 'none'";
  assert.equal(headers["Content-Security-Policy"], fixed + "; frame-ancestors 'none'");
  const shop = { origin: "https://shop.example", name: "Shop", address: sampleAddress };
  // Exercise policy deduplication even though the registry now rejects duplicate origins.
  const injected = new Map([["one", shop], ["two", { ...shop, origin: "https://other.example" }], ["three", shop]]);
  for (const name of ["index.html", "production.html", "demo.html"]) {
    for (const shops of [registry(), registry({ one: shop }), injected]) {
      const expected = name === "demo.html" ? "'none'" : [...new Set(Array.from(shops.values(), s => s.origin))].join(" ") || "'none'";
      const policy = (await buildPage(name, shops)).match(/http-equiv="Content-Security-Policy" content="([^"]+)"/)?.[1];
      assert.equal(policy, "default-src 'none'; connect-src " + expected + "; " + fixed);
    }
  }
  assert.equal(headers["Cross-Origin-Opener-Policy"], "same-origin");
  assert.equal(headers["X-Frame-Options"], "DENY");
  assert.equal(headers["Referrer-Policy"], "no-referrer");
  assert.equal(headers["X-Content-Type-Options"], "nosniff");
  assert.equal(headers["Permissions-Policy"], "camera=(), microphone=(), geolocation=(), payment=()");
});

test("production includes the wallet binding and excludes the labelled demo", async () => {
  const page = readFileSync(join(root, "hosted/demo.html"), "utf8");
  assert.match(page, /<title>.*demo/i);
  assert.match(page, />Demo<\/span>/);
  assert.match(readFileSync(join(root, "README.md"), "utf8"), /^# .*demo/im);
  const production = readFileSync(join(root, "hosted/production.html"), "utf8");
  assert.match(production, /assets\/production\.js/);
  const { scripts } = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));
  assert.equal(scripts.build, "node build.mjs");
  const result = await bundles();
  const bundle = result.outputFiles.find(file => file.path.endsWith("/production.js"))!;
  const bytes = bundle.contents.length;
  assert.ok(bytes <= 100 * 1024, `Production bundle exceeds 100 KiB (${bytes} bytes)`);
  // No demo module contributes code to production.
  for (const input of Object.keys(result.metafile.outputs["dist/assets/production.js"].inputs)) {
    assert.doesNotMatch(input, /^hosted\/(?:demo|main|fake-source)\.ts$/);
  }
  assert.match(bundle.text, /\.zenvoy\/v1\/invoice/);
  for (const file of result.outputFiles) {
    assert.doesNotMatch(file.text, /zenvoy-(?:mac|key-id|timestamp|request-id)|private.key|api.key|secret|begin .*private key|[a-f0-9]{64}/i);
  }
  assert.match(bundle.text, /zcash_requestAccounts/);
  assert.doesNotMatch(bundle.text, /FakeInvoiceSource|demoOptions|simulatePayment|report-7J4D-6TW3/);
});

test("checkout uses the new accent, wordmark and titles", () => {
  const violations: string[] = [];
  for (const dir of ["hosted", "ui"]) {
    for (const file of ts.sys.readDirectory(join(root, dir))) {
      const source = readFileSync(file, "utf8");
      if (/#bd9af{2}/i.test(source)) violations.push(file + " accent");
      if (/<title>[^<]*zenvoy402|document\.title\s*=[^;]*zenvoy402/i.test(source)) violations.push(file + " title");
      const logo = source.match(/class=["']logo["'][^>]*>(.*?)<\/div>/is)?.[1] ?? "";
      if (/zenvoy\s*402/i.test(logo.replace(/<[^>]+>/g, ""))) violations.push(file + " logo");
    }
  }
  assert.deepEqual(violations, []);
});

test("every hosted page has the gold tab icon", () => {
  for (const name of ["index", "demo", "production"]) {
    const page = readFileSync(join(root, `hosted/${name}.html`), "utf8");
    assert.match(page, /<link rel="icon" href="\.\/icon\.svg" type="image\/svg\+xml">/, name);
  }
  assert.match(readFileSync(join(root, "hosted/icon.svg"), "utf8"), /#f4b728/);
});

test("the hosted masthead has no board-specific desktop label", () => {
  const page = readFileSync(join(root, "hosted/demo.html"), "utf8");
  assert.doesNotMatch(page, /\bDesktop\b/);
});

test("the deploy root uses the production entry and cannot simulate a receipt", () => {
  const rootPage = readFileSync(join(root, "hosted/index.html"), "utf8");
  assert.doesNotMatch(rootPage, /assets\/main\.js|zenvoy-checkout/);
  assert.equal(rootPage, readFileSync(join(root, "hosted/production.html"), "utf8"));
  assert.match(readFileSync(join(root, "hosted/demo.html"), "utf8"), /<title>Demo/);
});

test("deployment uses the checked build script", () => {
  const config = JSON.parse(readFileSync(join(root, "vercel.json"), "utf8"));
  assert.equal(config.buildCommand, "npm run build");
});

test("deployment installs the lock without dependency lifecycle scripts", () => {
  const config = JSON.parse(readFileSync(join(root, "vercel.json"), "utf8"));
  assert.equal(config.installCommand, "npm ci");
  const npmrc = readFileSync(join(root, ".npmrc"), "utf8");
  assert.match(npmrc, /^ignore-scripts=true$/m);
  assert.match(npmrc, /^save-exact=true$/m);
});

test("local instructions link to the explicit demo and the versioned invoice profile", () => {
  const guide = readFileSync(join(root, "README.md"), "utf8");
  assert.match(guide, /http:\/\/127\.0\.0\.1:8080\/demo\.html/);
  assert.match(guide, /\(spec\/v1\.md\)/);
  assert.doesNotMatch(guide, /root page is a demo/i);
});

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { mock, test } from "node:test";
import { Script } from "node:vm";
import { bundles } from "../build.mjs";
import { sampleAddress } from "../hosted/fake-source.ts";

const shop = { name: "Test Shop", origin: "https://shop.example", address: sampleAddress };

async function entry(origin = shop.origin, development = false) {
  // Add the shop only to esbuild's in-memory copy of the empty registry.
  const { outputFiles } = await bundles(development, [{
    name: "test-shop",
    setup(build) {
      build.onLoad({ filter: /core\/registry\.ts$/ }, ({ path }) => ({
        contents: readFileSync(path, "utf8") + '\nshops.push(["store", ' + JSON.stringify({ ...shop, origin }) + ']);',
        loader: "ts",
      }));
    },
  }]);
  return new Script(outputFiles.find(file => file.path.endsWith("/production.js"))!.text);
}

function open(script: Script, pathname = "/", search = "") {
  const location = { pathname, search, hash: "#1.store.order_42.Lw", reload: mock.fn() };
  const window = new EventTarget();
  const main = { replaceChildren: mock.fn() };
  const start = mock.fn();
  const document = {
    querySelector: (selector: string) => selector === "#invoice" ? main : new EventTarget(),
    createElement: () => ({ append() {} }),
  };
  const customElements = {
    define(name, element) {
      if (name === "zenvoy-checkout") element.prototype.start = start;
    },
  };
  script.runInNewContext({
    location, window, document, HTMLElement: class {}, customElements, URL, TextEncoder, atob, btoa,
  });
  return { main, start, window, location };
}

const production = await entry();

for (const [guard, path, search] of [["path", "/other", ""], ["query", "/", "?extra=1"]]) {
  test("the production " + guard + " guard leaves a valid fragment inactive", () => {
    const { main, start } = open(production, path, search);
    assert.equal(main.replaceChildren.mock.callCount(), 0);
    assert.equal(start.mock.callCount(), 0);
  });
}

test("only the development build accepts an HTTP localhost shop", async () => {
  const local = "http://localhost";
  const release = await entry(local);
  assert.throws(() => open(release), /Invalid shop settings/);
  assert.equal(open(await entry(local, true)).start.mock.callCount(), 1);
});

test("hashchange reloads the hosted page", () => {
  const { window, location } = open(production);
  assert.equal(location.reload.mock.callCount(), 0);
  window.dispatchEvent(new Event("hashchange"));
  assert.equal(location.reload.mock.callCount(), 1);
});

test("a valid root link starts the mounted checkout with the registered shop and nonce", () => {
  const { main, start } = open(production);
  assert.equal(main.replaceChildren.mock.callCount(), 1);
  assert.equal(start.mock.callCount(), 1);
  const call = start.mock.calls[0];
  assert.equal(call.this, main.replaceChildren.mock.calls[0].arguments[0]);
  const { merchant, merchantId, nonce } = call.arguments[0];
  assert.equal(merchantId, "store");
  assert.deepEqual({ ...merchant }, { ...shop, supportContact: undefined });
  assert.equal(nonce, "order_42");
});

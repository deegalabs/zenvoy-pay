import { createServer, request } from "node:http";
import { duplexPair } from "node:stream";
import { once } from "node:events";
import type { TestContext } from "node:test";
import type { State } from "../core/invoice-source.ts";
import { sampleAddress, sampleNonce } from "../hosted/fake-source.ts";

export function answer(state: State = "CREATED") {
  return {
    result: "invoice", state, invoice_key: "0x" + "12".repeat(32),
    closes_at_ms: 1_900_000_030_000, server_time_ms: 1_900_000_000_000,
    payout_amount: "123456789012345678901234", payout_decimals: 18,
    challenge: {
      scheme: "exact", network: "zcash:testnet", asset: "ZEC", payTo: sampleAddress, amount: "100000000",
      maxTimeoutSeconds: 300, extra: { memoBinding: { version: 1, nonce: sampleNonce } },
    },
    ...(state === "UNDER_REVIEW" && { reason: "dropped", received: "0" }),
    ...(state === "UNDERPAID" && { received: "1" }),
  };
}

// Exercise the same Node HTTP parser and server on machines that forbid binding a port.
export async function serveShop(t: TestContext, read: () => object) {
  const calls: object[] = [];
  const server = createServer(async (req, res) => {
    let body = "";
    for await (const part of req) body += part;
    calls.push({ method: req.method, path: req.url, headers: req.headers, body });
    res.writeHead(200, { "Content-Type": "application/json", "Cache-Control": "no-store" });
    res.end(JSON.stringify(read()));
  });
  t.after(() => {
    server.closeAllConnections();
    server.close();
  });
  try {
    await once(server.listen(0, "127.0.0.1"), "listening");
    return { calls, origin: "http://127.0.0.1:" + server.address()!.port };
  } catch (error) {
    if (error.code !== "EPERM" && error.code !== "EACCES") throw error;
    t.diagnostic("Loopback bind denied. Using a stream pair for the local HTTP server.");
  }
  t.mock.method(globalThis, "fetch", (url, init) => new Promise((resolve, reject) => {
    const req = request(url, {
      method: init.method, headers: init.headers, signal: init.signal,
      createConnection() {
        const [client, remote] = duplexPair();
        server.emit("connection", remote);
        return client;
      },
    }, async res => {
      let body = "";
      for await (const part of res) body += part;
      resolve(new Response(body, { status: res.statusCode, headers: res.headers }));
    });
    req.on("error", reject);
    req.end(init.body);
  }));
  return { calls, origin: "http://127.0.0.1" };
}

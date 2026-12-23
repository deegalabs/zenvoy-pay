import { memoBytes, paymentMemo, validateRecipient } from "../core/validation.ts";
import { parseAmount } from "../core/zip321.ts";
import { hasTestnetOrchard } from "../core/unified-address.ts";
import { WalletError, type Network, type Wallet } from "./types.ts";

type NoirRequest =
  | { method: "zcash_requestAccounts" }
  | { method: "zcash_sendTransaction"; params: [
      { to: string; amount: string; memo: string; fundingSource: "shielded" },
    ] };

export interface NoirProvider {
  request(args: NoirRequest): Promise<unknown>;
}

export function noirProvider(win: Window | {
  noirwallet?: { isNoirWallet?: unknown; zcash?: NoirProvider };
}): NoirProvider | undefined {
  try {
    const wallet = "noirwallet" in win ? win.noirwallet : undefined;
    if (wallet?.isNoirWallet !== true) return undefined;
    const provider = wallet.zcash;
    return typeof provider?.request === "function" ? provider : undefined;
  } catch {
    return undefined;
  }
}

export function noirWallet(provider: NoirProvider | undefined): Wallet {
  let attempts = 0;
  let network: Network = "unknown";

  async function request(args: NoirRequest) {
    if (!provider) throw new WalletError("MISSING_WALLET");
    const { method } = args;
    try {
      return await provider.request(args);
    } catch {
      throw new WalletError(method === "zcash_requestAccounts" ? "DECLINED" : "UNKNOWN");
    }
  }

  return {
    async connect() {
      const attempt = ++attempts;
      network = "unknown";
      const result = await request({ method: "zcash_requestAccounts" });
      // Stop a superseded caller before it can borrow the newer network.
      if (attempt !== attempts) throw new WalletError("WRONG_NETWORK");
      try {
        const shielded = result && typeof result === "object" && !Array.isArray(result) &&
          Object.hasOwn(result, "shielded") ? (result as { shielded: unknown }).shielded : undefined;
        // Reading an injected getter can itself start another connection.
        if (attempt !== attempts) throw new WalletError("WRONG_NETWORK");
        if (typeof shielded === "string" && hasTestnetOrchard(shielded)) network = "testnet";
      } catch {
        throw new WalletError("WRONG_NETWORK");
      }
    },
    async network() { return network; },
    async pay({ address, amountZec, memo }) {
      validateRecipient(address);
      parseAmount(amountZec);
      memoBytes(paymentMemo(memo));
      const txid = await request({
        method: "zcash_sendTransaction",
        params: [{ to: address, amount: amountZec, memo, fundingSource: "shielded" }],
      });
      if (typeof txid !== "string" || !txid.trim()) throw new WalletError("UNKNOWN");
      return { txid };
    },
  };
}

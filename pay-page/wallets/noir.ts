import { WalletError, type Network, type Wallet } from "./types.ts";

export interface NoirSdk {
  connect(): Promise<void>;
  network(): Promise<Network>;
  zcash: {
    sendTransaction(request: { to: string; amount: string; memo: string }): Promise<{ txid?: string }>;
  };
}

export function noirWallet(sdk: NoirSdk | undefined): Wallet {
  function client(): NoirSdk {
    if (!sdk) throw new WalletError("MISSING_WALLET");
    return sdk;
  }

  return {
    async connect() { await client().connect(); },
    async network() { return client().network(); },
    async pay({ address, amountZec, memo }) {
      const result = await client().zcash.sendTransaction({ to: address, amount: amountZec, memo });
      if (!result) throw new WalletError("UNKNOWN");
      return result.txid ? { txid: result.txid } : { noTxid: true };
    },
  };
}

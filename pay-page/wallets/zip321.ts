import { paymentMemo } from "../core/validation.ts";
import { parseAmount, zip321 } from "../core/zip321.ts";
import type { Network, Payment, Wallet } from "./types.ts";

export function paymentUri({ address, amountZec, memo }: Payment): string {
  return zip321(address, parseAmount(amountZec), paymentMemo(memo));
}

// A protocol URI alone cannot tell us the receiving wallet's network.
export function zip321Wallet(
  open: (uri: string) => void | Promise<void>,
  network: () => Promise<Network> = async () => "unknown",
): Wallet {
  return {
    async connect() {},
    network,
    async pay(payment) {
      await open(paymentUri(payment));
      return { noTxid: true };
    },
  };
}

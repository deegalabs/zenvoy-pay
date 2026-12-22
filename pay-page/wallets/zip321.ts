import { parseAmount, zip321 } from "../core/zip321.ts";
import type { Payment, Wallet } from "./types.ts";

export function paymentUri({ address, amountZec, memo }: Payment): string {
  return zip321(address, parseAmount(amountZec), memo);
}

// The host supplies the protocol handler, so a demo never launches another app.
export function zip321Wallet(open: (uri: string) => void | Promise<void>): Wallet {
  return {
    async connect() {},
    async network() { return "unknown"; },
    async pay(payment) {
      await open(paymentUri(payment));
      return { noTxid: true };
    },
  };
}

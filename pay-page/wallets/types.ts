export type Network = "testnet" | "mainnet" | "unknown";
export type Payment = Readonly<{ address: string; amountZec: string; memo: string }>;
export type PayResult = { txid: string } | { noTxid: true };

export interface Wallet {
  connect(): Promise<void>;
  network(): Promise<Network>;
  pay(payment: Payment): Promise<PayResult>;
}

export class WalletError extends Error {
  readonly reason: "DECLINED" | "MISSING_WALLET" | "NO_HANDLER" | "WRONG_NETWORK" | "UNKNOWN";
  constructor(reason: WalletError["reason"]) {
    super(reason);
    this.reason = reason;
  }
}

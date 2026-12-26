import { canPay, clock, due, InvalidInvoice, invoiceMemo, paymentNetwork, validateInvoice, type Invoice } from "./invoice-source.ts";
import { amountZec } from "./zip321.ts";
import { WalletError, type Payment, type PayResult, type Wallet } from "../wallets/types.ts";

export function preparePayment(invoice: Invoice, nonce: string, now = clock()): Payment {
  validateInvoice(invoice, nonce);
  if (!canPay(invoice, now)) throw new InvalidInvoice("Payment window closed");
  return { address: invoice.address, amountZec: amountZec(due(invoice)), memo: invoiceMemo(nonce) };
}

export class ReadFailed extends Error {}
export class ConnectionTimeout extends Error {}

// Only connection can time out safely. Once pay starts, the wallet may broadcast.
async function connectWithTimeout(wallet: Wallet) {
  let timer: number | undefined;
  const timeout = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new ConnectionTimeout()), 60_000);
  });
  try {
    await Promise.race([wallet.connect(), timeout]);
  } finally {
    clearTimeout(timer);
  }
}

export async function sendPayment(
  invoice: Invoice, nonce: string, wallet: Wallet, stillCurrent: () => boolean, refresh: () => Promise<boolean>,
): Promise<PayResult> {
  const payment = preparePayment(invoice, nonce);
  function checkReview() {
    if (!stillCurrent() || !canPay(invoice)) throw new InvalidInvoice("Invoice changed");
  }

  checkReview();
  await connectWithTimeout(wallet);
  checkReview();
  const network = await wallet.network();
  if (network !== paymentNetwork) throw new WalletError("WRONG_NETWORK");
  checkReview();
  if (!await refresh()) throw new ReadFailed();
  checkReview();
  return wallet.pay(payment);
}

import { canPay, due, InvalidInvoice, validateInvoice, type Invoice } from "./invoice-source.ts";
import { amountZec } from "./zip321.ts";
import { WalletError, type Payment, type PayResult, type Wallet } from "../wallets/types.ts";

export function preparePayment(invoice: Invoice, nonce: string, now = Date.now()): Payment {
  validateInvoice(invoice, nonce, now);
  if (!canPay(invoice, now)) throw new InvalidInvoice("Payment window closed");
  return { address: invoice.address, amountZec: amountZec(due(invoice)), memo: invoice.memo };
}

export async function sendPayment(
  invoice: Invoice, nonce: string, wallet: Wallet, stillCurrent: () => boolean,
): Promise<PayResult> {
  const payment = preparePayment(invoice, nonce);
  function checkReview() {
    if (!stillCurrent() || !canPay(invoice)) throw new InvalidInvoice("Invoice changed");
  }

  checkReview();
  await wallet.connect();
  checkReview();
  const network = await wallet.network();
  if (network !== "testnet" && network !== "unknown") throw new WalletError("WRONG_NETWORK");
  checkReview();
  return wallet.pay(payment);
}

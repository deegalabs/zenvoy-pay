# spec

- `v1.md`: rules, owners and parameters of the facilitator, version 1.
- `x402-zcash-client.md`: the memo-binding rules of Zenvoy402's client profile; `v1.md` builds on its server rules.
  `x402-zcash-client.sha256` pins this copy.
- `vectors/`: test vectors shared by every implementation of the spec. `states.json` and `deadline.json` hold sections 3 and 2.4 of `v1.md`.
  `keys.json` holds section 2.2 of `v1.md`.
  `rate.json` holds the payout of an amount at a fixed rate, section 2.6 of `v1.md`.
  `digest.json` holds the request digest of section 2.7 and `mac.json` the MAC of a merchant request of
  section 2.8.
  `memo.json` holds the memo of section 2.3 of
  `v1.md` and the nonces that a client accepts (section 2.2). Until the facilitator reads memos, only the pay page's tests read it.
- `abi/`: ABI of the settlement contract, the single source for the Rust side.

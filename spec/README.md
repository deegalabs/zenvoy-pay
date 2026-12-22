# spec

- `v1.md`: rules, owners and parameters of the facilitator, version 1.
- `x402-zcash-client.md`: the memo-binding rules of Zenvoy402's client profile; `v1.md` builds on its server rules.
- `vectors/`: test vectors shared by every implementation of the spec. `memo.json` holds section 2.3 of `v1.md`; no
  test reads it until a component builds or reads a memo.
- `abi/`: ABI of the settlement contract, the single source for the Rust side.

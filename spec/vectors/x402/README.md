# x402 `exact` vectors for Zcash

Copied from the client test fixtures of [Zenvoy402](https://github.com/deegalabs/zenvoy402). Each file wraps one fixture:

- `source`: repository, commit and path the fixture was copied from.
- `kind`: `challenge` (a `PAYMENT-REQUIRED` body) or `settlement` (a `PAYMENT-RESPONSE` body).
- `expect` (challenges only): `payable`, or `refused` with the reason the Zenvoy402 client gives.
- `body`: the fixture, unchanged.

The fixtures were derived by hand from the client specification. They were **not** captured from
a live merchant or facilitator, so passing them shows agreement with that client's rules, not with
every x402 implementation. The address in them is a unit-test address.

`crates/core/tests/vectors.rs` loads every file and fails when one does not name its source
commit. To update, copy the files again from one commit and change the commit in every file and in
that test.

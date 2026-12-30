# Memo binding of the Zenvoy402 client profile

This is the text that [`v1.md`](v1.md) takes its rules from. Everything below the line is section 3 of
`docs/spec/x402-zcash-client.md` of Zenvoy402 at commit `2ac392797609031090a56335c385b3e3009a5d57`, up to and
including 3.3. One sentence that depends on section 4 is left out of the last list of 3.3; nothing else is
changed. The original is [in Zenvoy402, at that commit](https://github.com/deegalabs/zenvoy402/blob/2ac392797609031090a56335c385b3e3009a5d57/docs/spec/x402-zcash-client.md).

The text refers to sections 3.4 (test cases of its demo merchant) and 4 (how the client retries), to crates and
to a demo merchant. Those are parts of Zenvoy402 and are not copied here. Terms such as the base scheme, `accepted`
and `payload` are those of the x402 v2 `exact` scheme.

---

## 3. Memo-binding extension (optional)

Purpose: in the base scheme a payment is checked by amount and payee only. With this extension a payment is accepted for exactly one challenge, and a challenge belongs to exactly one request.

Status: the client rules (3.1) are implemented in `crates/zenvoy-x402` and `crates/zenvoyd`. Zenvoy402 ships no seller. The server rules (3.2, 3.3) are what the client relies on; the demo merchant (`demo/merchant`, DEMO ONLY) follows them, and the vectors in 3.4 are its offline tests.

The server MAY include in `extra`:

```json
"extra": { "memoBinding": { "version": 1, "nonce": "<1–64 chars of [A-Za-z0-9_-]>" } }
```

### 3.1 Client rules

- C1. When `memoBinding` is present and valid, the client MUST write exactly this UTF-8 text memo on the payment output: `x402:v1:nonce=<nonce>`.
- C2. An invalid `memoBinding` (unknown version, characters outside the set, empty, longer than 64) MUST make the client refuse the option rather than pay without binding.
- C3. The memo MUST NOT contain the URL or any other request data: only the nonce.
- C4. The client MUST echo the selected option in `accepted` exactly as received.
- C5. The client MUST send a payment proof only with the request that received the challenge it paid: the same method, the same URL, the same payee and the same body. It MUST NOT send it to another URL and MUST NOT follow a redirect with it.

### 3.2 Server rules: issuing

A server that offers the extension:

- S1. MUST generate each nonce with a cryptographically secure random generator, with at least 128 bits of entropy, and MUST NOT issue the same nonce twice.
- S2. MUST be able to recover, from a nonce alone, the challenge it issued it with (the challenge record): the request the challenge answered (method and URL, and a digest of any other part of the request that the price or the response depends on, such as the body), the `amount`, the `payTo`, the `network` and the time the nonce expires. It either stores the record or encodes or authenticates the record in the nonce with a key only the server holds. Where verification is delegated to another party, the issuer gives that party the record; the verifier never takes it from the payment proof.
- S3. MUST keep a nonce valid for at least `maxTimeoutSeconds` after it was issued, plus the time its own confirmation rule needs.
- S4. MUST keep earlier nonces valid when it issues a new challenge for the same request: a nonce ends only by being used or by expiring. (A client that already paid answers a new challenge for the same request with the proof of the payment it made.)
- S5. MUST require the binding for every payment to a `payTo` on which it offers the extension: it MUST NOT accept a proof without a nonce for that `payTo`, or for any address that shares a receiver with it.

Informative: a client remembers a pending payment for `maxTimeoutSeconds` plus its own retry window (section 4; 120 s by default in `zenvoyd`), so a server that keeps a nonce for exactly the S3 minimum may refuse the client's last presentation of a proof. A server SHOULD keep a nonce valid for at least `maxTimeoutSeconds` plus the client's retry window plus its own confirmation time. The demo merchant issues `maxTimeoutSeconds: 120`, keeps a nonce for 600 s and accepts at most 18 required confirmations, which meets S3 (120 s + 18 × 25 s = 570 s < 600 s); the SHOULD above (120 s + 120 s + n × 25 s < 600 s) holds up to 14 confirmations.

### 3.3 Server rules: verifying

Everything in the payment proof (`resource`, `accepted`, `payload`) is supplied by the payer.

- V0. The server MUST use the nonce in `accepted` only to find its challenge record, and MUST take every value it checks from that record, never from the proof.

The server MUST serve the resource only if all of the following hold:

- V1. The nonce is one it issued, has not expired and has not been used.
- V2. The request carrying the proof is the request in the challenge record: same method, same URL, and the same digest where one was recorded.
- V3. The transaction named by `payload.txid`, on the record's `network`, has outputs the server can decrypt that are addressed to the record's `payTo` and whose memo (trailing zero padding removed) is exactly `x402:v1:nonce=<nonce>`.
- V4. The values of those outputs, and of no other output, add up to at least the record's `amount`. An output counts for one nonce only.
- V5. The server's own confirmation rule is met.

Then:

- V6. The server MUST mark the nonce as used in the same step in which it decides to serve, so that two requests carrying the same nonce are never both served, and MUST keep it marked for as long as it could still recognize the nonce as issued (a restart does not forget a used nonce that is still recognizable).
- V7. A check that fails MUST NOT mark the nonce as used.
- V8. The server SHOULD mark the nonce as used only together with a successful (2xx) response.

Informative:

- A server SHOULD NOT let its answer to a proof depend on whether it has seen the transaction before, unless the proof carries a nonce it issued for that request.
- When the nonce check (V0–V2) passes and a later check fails (the transaction is not found yet, too few confirmations, too little paid), the nonce is still valid. A server SHOULD answer with the challenge of that nonce (same nonce, `amount` and `payTo`) rather than issue a new one, so that a limit on outstanding challenges does not refuse a request that carries a proof whose nonce still holds.

A client that does not implement the extension writes no memo, so a server applying S5 refuses its payment; the base scheme cannot mark an extension as required. A server that does not implement the extension ignores the memo.

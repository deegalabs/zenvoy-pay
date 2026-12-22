# Does RUSTSEC-2026-0387 reach the `alloy` signer?

- **Question** (#103): the advisory says that some `crypto-bigint` operations can branch on secret values. Does
  the local signer of `alloy` 2.9.0 use them on the key or the nonce?
- **Status:** answered for one version set and x86_64 Linux. One decision is open, see "What follows".
- **Measured:** 2026-12-22, `rustc` 1.99.1.

## Answer

**The advisory applies: signing uses the listed subtraction on secret values.** In the release builds tested on
x86_64, no branch or memory index inside that subtraction depended on the key or the nonce. The other listed
operations are not used. This describes the binaries tested, not the source: the advisory itself says that the
result depends on the compiler and the CPU.

## What the code uses

`PrivateKeySigner` signs with `k256` 0.13.4, through `ecdsa` 0.16.9 and `rfc6979` 0.4.0. Its scalar arithmetic
uses `crypto-bigint` 0.5.5. The advisory has a fix only from 0.7.6 on, and 0.7.9 is the first fixed version not
yanked. The 0.5 line has no fix, and `k256` 0.13 cannot use 0.7.

| Operation in the advisory | Used on secret values by the signer |
|---|---|
| Subtraction | **Yes**: `Uint::sbb` in scalar addition, subtraction, negation and comparison |
| Zero counting | No |
| Division | No |
| Montgomery multiplication | No: `k256` has its own multiplication, reduction and inversion |
| `UintRef` equality, `BoxedMontyForm::invert` | Do not exist in 0.5.5 |

The subtraction in 0.5.5 is older code than the one fixed upstream, so neither the advisory nor its fix says
directly how 0.5.5 behaves. That is why it was measured.

## What the binary does

The key was marked as undefined memory for `valgrind`, which then reports each branch or memory index that
depends on it, or on the nonce derived from it. `sign` signs 64 hashes; `load` builds the signer from the key
bytes and computes its address. The control calls `invert_vartime`, which branches on its input on purpose.

| Build | Control | Load key | Sign |
|---|---|---|---|
| `opt-level = 3` (the service's profile) | 1206 reports, 6 places | 5, 5 places | 954, 16 places |
| the same, fat LTO, one codegen unit | 1206, 5 | 3, 3 | 890, 15 |
| `opt-level = "s"` | 1114, 6 | 4, 4 | 925, 15 |
| `opt-level = 3`, overflow checks on | 1206, 7 | **47,192, 5,743** | **1,406,586, 3,252** |

The control was detected in every build. In the first three builds, the source lines of all places were read:

- **Checks with one practical outcome:** key in range, nonce in range, inverse exists, `r` and `s` not zero.
  The other outcome has a negligible probability for a valid key.
- **Public data:** checks on the finished signature, and the tag byte of the public key.
- **The low-`s` rule** (`ecdsa` `normalize_s`): the branch tells whether `s` was negated. Both forms are valid
  signatures for the same key, so I read this as no information about the key.
- **Zero test in negation** (`crypto-bigint` `neg_mod`): written without a branch, compiled into one. It differs
  only for the value zero.

The last item matters beyond its effect: the compiler did turn branch-free source into a branch in this very
crate. Another compiler version could do so in a worse place.

**With overflow checks on, the result does not hold.** Thousands of places branch on secret values, in the field
and scalar multiplication too. They look like the overflow checks themselves, but were not read one by one. The
service's release profile does not turn these checks on; development builds do.

## What follows

1. **Open decision, for the ADR owner.** ADR-0001 replaces the fallback "on an advisory in the signing path
   without a fix", and also lists this advisory as an accepted exception. The advisory is in the signing path
   and has no fix that `k256` 0.13 can use. Read strictly, the replacement rule is already met. Either the ADR
   says why this one is accepted, or the fallback signs with something else.
2. A possible way out: keep `alloy` for calls and encoding, and sign with the `secp256k1` crate that the narrow
   client already uses. It was not built or measured here.
3. If the exception is accepted, a reason that matches the evidence:

   > k256 0.13 uses the listed subtraction on secret scalars; no fix exists for crypto-bigint 0.5. No
   > secret-dependent branch found inside it in x86_64 release builds with rustc 1.99.1 (docs/spikes). Repeat
   > the check on a toolchain, profile or target change. Never sign with overflow checks on.

4. The other exception, RUSTSEC-2024-0436, is about `paste` 1.0.15, which is unmaintained. It is a procedural
   macro used by `syn-solidity`: it runs at build time and is not in the binary.

`deny.toml` is unchanged: `alloy` is not in the product's tree.

## Not shown

- Other targets, such as AArch64, other compiler versions and other profiles.
- Instructions whose duration depends on the data, power or electromagnetic measurements: `valgrind` sees
  only branches and memory indexes.
- Code that the 64 signatures did not run.
- That an attacker could or could not use a leak. This note does not estimate it.

## How

`spikes/alloy-fallback/run-ct.sh`; raw output in
[`output/ct.txt`](../../spikes/alloy-fallback/output/ct.txt), with one line per group of places.

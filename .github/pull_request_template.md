## What and why

<!-- One paragraph. Link the issue/ADR. -->

## Evidence

<!-- Tests added/changed, testnet transactions, and the README checks that ran, with the commit. "None" is a valid answer only for docs-only PRs. -->

## AI use

<!-- Tool, scope (code, tests, docs, PR text), who reviewed it, and which automated reviews or audits were run. "None" if no AI tool was used. -->

## Checklist

- [ ] The checks in the README that this change calls for pass
- [ ] `cargo deny` and `cargo audit` pass (any new exception has a reason)
- [ ] No secret (seed, viewing key, settler key, MAC secret) can reach logs, errors, URLs, responses or the repository
- [ ] A payout happens at most once per invoice; failure modes fail closed
- [ ] No `unwrap`/`expect`/`panic` in non-test code; new dependencies justified
- [ ] Docs updated (README, `spec/v1.md`, ADR, `contracts/README.md`, `evidence/PROOF.md`) where behavior changed
- [ ] Deferred work filed as issues
- [ ] English only; Conventional Commit messages; `Co-Authored-By` trailer on commits prepared with AI

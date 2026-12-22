# spec/abi

`Settlement.json` is the whole ABI of `contracts/src/Settlement.sol`: the only source of that interface for the Rust
side, whose encoder is planned (M2). Never edit it by hand. After a change to the contract's interface, regenerate it
with the pinned Foundry, from `contracts/`:

```sh
forge inspect Settlement abi --json > ../spec/abi/Settlement.json
```

`contracts/test/Abi.t.sol` fails while the file and the compiled contract differ.

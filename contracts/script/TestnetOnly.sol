// SPDX-License-Identifier: MIT
pragma solidity 0.8.39;

import {Script} from "forge-std/Script.sol";

/// @dev Every script that sends transactions runs on BSC testnet or on a local chain, and nowhere else.
abstract contract TestnetOnly is Script {
    uint256 private constant BSC_TESTNET = 97;
    uint256 private constant LOCAL = 31337;

    error UnsupportedChain(uint256 chainId);

    modifier testnetOnly() {
        _requireTestnet();
        _;
    }

    function _requireTestnet() private view {
        if (block.chainid != BSC_TESTNET && block.chainid != LOCAL) revert UnsupportedChain(block.chainid);
    }
}

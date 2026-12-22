// SPDX-License-Identifier: MIT
pragma solidity 0.8.39;

import {Script} from "forge-std/Script.sol";
import {Settlement} from "../src/Settlement.sol";

/// @notice Registers a merchant's payout address. Run it with the owner key, off the facilitator host: the contract
/// reverts for any other key. Environment: SETTLEMENT, MERCHANT.
contract RegisterMerchant is Script {
    function run() external {
        register(Settlement(vm.envAddress("SETTLEMENT")), vm.envAddress("MERCHANT"));
    }

    function register(Settlement settlement, address merchant) public {
        vm.broadcast();
        settlement.registerMerchant(merchant);
    }
}

// SPDX-License-Identifier: MIT
pragma solidity 0.8.39;

import {Script, console} from "forge-std/Script.sol";
import {MockStablecoin} from "../src/MockStablecoin.sol";
import {Settlement} from "../src/Settlement.sol";

/// @notice Deploys the mock token and Settlement, and funds the float. Takes addresses only: neither the owner key
/// nor the settler key is needed here, and the deployer keeps no role and no tokens.
/// Environment: OWNER, SETTLER, DAILY_CAP, FLOAT, SUPPLY (amounts in the token's 18-decimal units).
contract Deploy is Script {
    uint256 internal constant BSC_TESTNET = 97;
    uint256 internal constant LOCAL = 31337;

    struct Config {
        address owner;
        address settler;
        uint256 dailyCap;
        uint256 float;
        uint256 supply;
    }

    error UnsupportedChain(uint256 chainId);

    function run() external returns (MockStablecoin token, Settlement settlement) {
        return deploy(
            Config({
                owner: vm.envAddress("OWNER"),
                settler: vm.envAddress("SETTLER"),
                dailyCap: vm.envUint("DAILY_CAP"),
                float: vm.envUint("FLOAT"),
                supply: vm.envUint("SUPPLY")
            })
        );
    }

    /// @dev Settlement's constructor refuses settler == owner. `forge script` simulates the whole run first, so a
    /// refusal there means nothing is broadcast.
    function deploy(Config memory c) public returns (MockStablecoin token, Settlement settlement) {
        if (block.chainid != BSC_TESTNET && block.chainid != LOCAL) revert UnsupportedChain(block.chainid);
        vm.startBroadcast();
        token = new MockStablecoin(c.supply);
        settlement = new Settlement(token, c.settler, c.owner, c.dailyCap);
        require(token.transfer(address(settlement), c.float));
        require(token.transfer(c.owner, c.supply - c.float));
        vm.stopBroadcast();
        console.log("token", address(token));
        console.log("settlement", address(settlement));
    }
}

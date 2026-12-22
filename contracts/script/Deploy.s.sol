// SPDX-License-Identifier: MIT
pragma solidity 0.8.39;

import {console} from "forge-std/Script.sol";
import {TestnetOnly} from "./TestnetOnly.sol";
import {MockStablecoin} from "../src/MockStablecoin.sol";
import {Settlement} from "../src/Settlement.sol";

/// @notice Deploys the mock token and Settlement, and funds the float. Takes addresses only: neither the owner key
/// nor the settler key is needed here. After a complete run, a deployer that is neither of them holds no role and no
/// tokens.
/// Environment: OWNER, SETTLER, DAILY_CAP, FLOAT, SUPPLY (amounts in the token's 18-decimal units).
contract Deploy is TestnetOnly {
    struct Config {
        address owner;
        address settler;
        uint256 dailyCap;
        uint256 float;
        uint256 supply;
    }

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
    function deploy(Config memory c) public testnetOnly returns (MockStablecoin token, Settlement settlement) {
        vm.startBroadcast();
        (, address deployer,) = vm.readCallers();
        // Printed before the deployment, so a refusal shows the two inputs.
        console.log("deployer (no role)              ", deployer);
        console.log("OWNER (merchants, cap, pause)   ", c.owner);
        console.log("SETTLER (hot key, settle only)  ", c.settler);
        token = new MockStablecoin(c.supply);
        settlement = new Settlement(token, c.settler, c.owner, c.dailyCap);
        require(token.transfer(address(settlement), c.float));
        require(token.transfer(c.owner, c.supply - c.float));
        vm.stopBroadcast();
        console.log("token, tUSDT (mock)             ", address(token));
        console.log("settlement contract             ", address(settlement));
    }
}

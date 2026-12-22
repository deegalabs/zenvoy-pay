// SPDX-License-Identifier: MIT
pragma solidity 0.8.39;

import {Test} from "forge-std/Test.sol";
import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";

/// Shows that the pinned compiler, OpenZeppelin and forge-std build together. No contract yet.
contract ToolchainTest is Test {
    function test_pinned_versions_build_together() public pure {
        assertEq(type(ERC20).name, "ERC20");
    }
}

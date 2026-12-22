// SPDX-License-Identifier: MIT
pragma solidity 0.8.39;

import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";

/// @title Test token paid out by Settlement on BSC testnet. It has no value.
/// @notice Fixed supply and no roles: nobody can mint after deployment.
contract MockStablecoin is ERC20 {
    constructor(uint256 supply) ERC20("tUSDT (mock)", "tUSDT (mock)") {
        _mint(msg.sender, supply);
    }
}

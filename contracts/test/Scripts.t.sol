// SPDX-License-Identifier: MIT
pragma solidity 0.8.39;

import {Test} from "forge-std/Test.sol";
import {Ownable} from "@openzeppelin/contracts/access/Ownable.sol";
import {Deploy} from "../script/Deploy.s.sol";
import {MockStablecoin} from "../src/MockStablecoin.sol";
import {Settlement} from "../src/Settlement.sol";

contract ScriptsTest is Test {
    address internal owner = makeAddr("owner");
    address internal settler = makeAddr("settler");
    Deploy internal script;

    function setUp() public {
        vm.chainId(97);
        script = new Deploy();
    }

    function _config(address owner_, address settler_) internal pure returns (Deploy.Config memory) {
        return Deploy.Config({owner: owner_, settler: settler_, dailyCap: 100e18, float: 1_000e18, supply: 5_000e18});
    }

    function test_deploy_setsRolesAndFloat() public {
        (MockStablecoin token, Settlement settlement) = script.deploy(_config(owner, settler));
        assertEq(settlement.owner(), owner);
        assertEq(settlement.settler(), settler);
        assertEq(address(settlement.token()), address(token));
        assertEq(settlement.dailyCap(), 100e18);
        assertEq(token.balanceOf(address(settlement)), 1_000e18);
        assertEq(token.balanceOf(owner), 4_000e18, "the rest goes to the owner, none to the deployer");
        assertEq(token.name(), "tUSDT (mock)");
        assertEq(token.symbol(), "tUSDT (mock)");
    }

    function test_deploy_refusesSettlerEqualToOwner() public {
        vm.expectRevert(Settlement.SettlerIsOwner.selector);
        script.deploy(_config(owner, owner));
    }

    function test_deploy_refusesOtherChains() public {
        vm.chainId(56);
        vm.expectRevert(abi.encodeWithSelector(Deploy.UnsupportedChain.selector, 56));
        script.deploy(_config(owner, settler));
    }

    function test_register_withSettlerKeyReverts() public {
        (, Settlement settlement) = script.deploy(_config(owner, settler));
        address merchant = makeAddr("merchant");
        vm.prank(settler);
        vm.expectRevert(abi.encodeWithSelector(Ownable.OwnableUnauthorizedAccount.selector, settler));
        settlement.registerMerchant(merchant);
        vm.prank(owner);
        settlement.registerMerchant(merchant);
        assertTrue(settlement.registered(merchant));
    }
}

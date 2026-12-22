// SPDX-License-Identifier: MIT
pragma solidity 0.8.39;

import {Test} from "forge-std/Test.sol";
import {Ownable} from "@openzeppelin/contracts/access/Ownable.sol";
import {Deploy} from "../script/Deploy.s.sol";
import {RegisterMerchant} from "../script/RegisterMerchant.s.sol";
import {TestnetOnly} from "../script/TestnetOnly.sol";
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
        assertEq(token.totalSupply(), 5_000e18, "nobody else holds any");
        assertEq(token.decimals(), 18);
        assertEq(token.name(), "tUSDT (mock)");
        assertEq(token.symbol(), "tUSDT (mock)");
    }

    function test_deploy_refusesSettlerEqualToOwner() public {
        vm.expectRevert(Settlement.SettlerIsOwner.selector);
        script.deploy(_config(owner, owner));
    }

    /// @dev Swapping OWNER and SETTLER here would make the key on the facilitator host the owner.
    function test_deploy_runReadsEachVariableIntoItsField() public {
        vm.setEnv("OWNER", vm.toString(owner));
        vm.setEnv("SETTLER", vm.toString(settler));
        vm.setEnv("DAILY_CAP", "7");
        vm.setEnv("FLOAT", "11");
        vm.setEnv("SUPPLY", "13");
        (MockStablecoin token, Settlement settlement) = script.run();
        assertEq(settlement.owner(), owner);
        assertEq(settlement.settler(), settler);
        assertEq(settlement.dailyCap(), 7);
        assertEq(token.balanceOf(address(settlement)), 11);
        assertEq(token.balanceOf(owner), 2);
    }

    /// forge-config: default.fuzz.runs = 1000
    function testFuzz_deploy_refusesOtherChains(uint64 id) public {
        vm.assume(id != 97 && id != 31337);
        _expectRefused(id);
    }

    function test_deploy_refusesKnownChains() public {
        uint256[6] memory ids = [uint256(1), 56, 96, 98, 204, 5611];
        for (uint256 i = 0; i < ids.length; i++) {
            _expectRefused(ids[i]);
        }
    }

    function _expectRefused(uint256 id) private {
        vm.chainId(id);
        vm.expectRevert(abi.encodeWithSelector(TestnetOnly.UnsupportedChain.selector, id));
        script.deploy(_config(owner, settler));
    }

    function test_deploy_allowsTheLocalChain() public {
        vm.chainId(31337);
        (, Settlement settlement) = script.deploy(_config(owner, settler));
        assertEq(settlement.owner(), owner);
    }

    function test_register_refusesOtherChains() public {
        (, Settlement settlement) = script.deploy(_config(tx.origin, settler));
        RegisterMerchant register = new RegisterMerchant();
        vm.chainId(56);
        vm.expectRevert(abi.encodeWithSelector(TestnetOnly.UnsupportedChain.selector, 56));
        register.register(settlement, makeAddr("merchant"));
    }

    /// @dev In a test, the script broadcasts from tx.origin, so tx.origin plays the key that runs it.
    function test_register_scriptWithOwnerKey() public {
        (, Settlement settlement) = script.deploy(_config(tx.origin, settler));
        address merchant = makeAddr("merchant");
        vm.setEnv("SETTLEMENT", vm.toString(address(settlement)));
        vm.setEnv("MERCHANT", vm.toString(merchant));
        new RegisterMerchant().run();
        assertTrue(settlement.registered(merchant));
    }

    function test_register_scriptWithSettlerKeyReverts() public {
        (, Settlement settlement) = script.deploy(_config(owner, tx.origin));
        RegisterMerchant register = new RegisterMerchant();
        vm.expectRevert(abi.encodeWithSelector(Ownable.OwnableUnauthorizedAccount.selector, tx.origin));
        register.register(settlement, makeAddr("merchant"));
    }
}

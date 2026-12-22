// SPDX-License-Identifier: MIT
pragma solidity 0.8.39;

import {Test, Vm} from "forge-std/Test.sol";
import {Ownable} from "@openzeppelin/contracts/access/Ownable.sol";
import {IERC20Errors} from "@openzeppelin/contracts/interfaces/draft-IERC6093.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {Pausable} from "@openzeppelin/contracts/utils/Pausable.sol";
import {MockStablecoin} from "../src/MockStablecoin.sol";
import {Settlement} from "../src/Settlement.sol";

/// @dev Returns false instead of reverting, as some deployed tokens do.
contract FalseReturningToken {
    function transfer(address, uint256) external pure returns (bool) {
        return false;
    }
}

/// @dev Token and settler at once, the only way a token callback gets past the settler check.
contract ReentrantSettlerToken {
    uint256 public transfers;
    bool public reentered;

    function settle(Settlement settlement, bytes32 nonceHash, address merchant, uint256 amount) external {
        settlement.settle(nonceHash, block.chainid, merchant, amount);
    }

    function transfer(address to, uint256 amount) external returns (bool) {
        if (++transfers == 1) {
            try this.settle(Settlement(msg.sender), keccak256("nonce-a"), to, amount) {
                reentered = true;
            } catch {}
        }
        return true;
    }
}

contract SettlementTest is Test {
    uint256 internal constant CHAIN = 97;
    uint256 internal constant CAP = 100e18;
    uint256 internal constant FLOAT = 1_000e18;
    bytes32 internal constant NONCE_HASH = keccak256("nonce-a");

    address internal owner = makeAddr("owner");
    address internal settler = makeAddr("settler");
    address internal merchant = makeAddr("merchant");
    address internal merchant2 = makeAddr("merchant2");
    address internal stranger = makeAddr("stranger");

    MockStablecoin internal token;
    Settlement internal settlement;

    function setUp() public {
        vm.chainId(CHAIN);
        vm.warp(1_800_000_000);
        token = new MockStablecoin(FLOAT);
        settlement = new Settlement(token, settler, owner, CAP);
        require(token.transfer(address(settlement), FLOAT));
        vm.startPrank(owner);
        settlement.registerMerchant(merchant);
        settlement.registerMerchant(merchant2);
        vm.stopPrank();
    }

    function _settle(bytes32 nonceHash, address to, uint256 amount) internal {
        vm.prank(settler);
        settlement.settle(nonceHash, CHAIN, to, amount);
    }

    // --- payment ---

    function test_settle_stateIsWrittenBeforeTheTransfer() public {
        ReentrantSettlerToken reentrant = new ReentrantSettlerToken();
        Settlement s = new Settlement(IERC20(address(reentrant)), address(reentrant), owner, CAP);
        vm.prank(owner);
        s.registerMerchant(merchant);
        reentrant.settle(s, NONCE_HASH, merchant, 5e18);
        assertFalse(reentrant.reentered(), "paid the same invoice again inside the transfer");
        assertEq(reentrant.transfers(), 1);
    }

    function test_settle_checksTheChainItRunsOn() public {
        vm.chainId(31337);
        vm.prank(settler);
        vm.expectRevert(abi.encodeWithSelector(Settlement.WrongChain.selector, CHAIN));
        settlement.settle(NONCE_HASH, CHAIN, merchant, 1);
        vm.prank(settler);
        settlement.settle(NONCE_HASH, 31337, merchant, 1);
    }

    function test_settle_paysMerchantAndMarksInvoice() public {
        bytes32 key = settlement.invoiceKey(NONCE_HASH, CHAIN);
        assertFalse(settlement.settled(key));
        _settle(NONCE_HASH, merchant, 5e18);
        assertTrue(settlement.settled(key));
        assertEq(token.balanceOf(merchant), 5e18);
        assertEq(token.balanceOf(address(settlement)), FLOAT - 5e18);
    }

    function test_settle_recordsWhatWasPaid() public {
        bytes32 key = settlement.invoiceKey(NONCE_HASH, CHAIN);
        assertEq(settlement.paymentOf(key), bytes32(0));
        _settle(NONCE_HASH, merchant, 5e18);
        assertEq(settlement.paymentOf(key), keccak256(abi.encode(merchant, 5e18)));
        assertEq(settlement.paymentHash(merchant, 5e18), keccak256(abi.encode(merchant, 5e18)));
        assertNotEq(settlement.paymentOf(key), settlement.paymentHash(merchant2, 5e18));
        assertNotEq(settlement.paymentOf(key), settlement.paymentHash(merchant, 1));
    }

    /// @dev The file that the Rust side reads too, so both derive the same keys. Its values were computed outside
    /// Solidity and Rust, with `cast keccak` and `cast abi-encode`; `on_chain` is a payout on BSC testnet.
    function test_keys_matchSharedVectors() public view {
        string memory json = vm.readFile("../spec/vectors/keys.json");
        for (uint256 i; i < 4; ++i) {
            string memory at = string.concat(".vectors[", vm.toString(i), "]");
            string memory nonce = vm.parseJsonString(json, string.concat(at, ".nonce"));
            assertEq(keccak256(bytes(nonce)), vm.parseJsonBytes32(json, string.concat(at, ".nonce_hash")));
            _checkKeys(json, at);
        }
        assertFalse(vm.keyExistsJson(json, ".vectors[4]"), "a vector is not read");
        _checkKeys(json, ".on_chain");
    }

    function _checkKeys(string memory json, string memory at) internal view {
        bytes32 nonceHash = vm.parseJsonBytes32(json, string.concat(at, ".nonce_hash"));
        uint256 chain = vm.parseJsonUint(json, string.concat(at, ".chain_id"));
        bytes32 key = vm.parseJsonBytes32(json, string.concat(at, ".invoice_key"));
        assertEq(settlement.invoiceKey(nonceHash, chain), key);
        address to = vm.parseJsonAddress(json, string.concat(at, ".merchant"));
        uint256 amount = vm.parseUint(vm.parseJsonString(json, string.concat(at, ".amount")));
        bytes32 paid = vm.parseJsonBytes32(json, string.concat(at, ".payment_hash"));
        assertEq(settlement.paymentHash(to, amount), paid);
    }

    /// @dev The whole log is compared, so an added field fails here.
    function test_settle_emitsExactlyKeyMerchantAmount() public {
        vm.recordLogs();
        _settle(NONCE_HASH, merchant, 5e18);
        Vm.Log[] memory logs = vm.getRecordedLogs();
        assertEq(logs.length, 2, "Settled and Transfer only");
        Vm.Log memory log = logs[0];
        assertEq(log.emitter, address(settlement));
        assertEq(log.topics.length, 3);
        assertEq(log.topics[0], keccak256("Settled(bytes32,address,uint256)"));
        assertEq(log.topics[1], keccak256(abi.encode(NONCE_HASH, CHAIN)));
        assertEq(log.topics[2], bytes32(uint256(uint160(merchant))));
        assertEq(log.data, abi.encode(uint256(5e18)));
    }

    function test_settle_sameMerchantAndAmountForTwoInvoices() public {
        _settle(NONCE_HASH, merchant, 5e18);
        _settle(keccak256("nonce-b"), merchant, 5e18);
        assertEq(token.balanceOf(merchant), 10e18);
    }

    // --- at most once ---

    function test_settle_duplicateReverts() public {
        _settle(NONCE_HASH, merchant, 5e18);
        bytes memory err =
            abi.encodeWithSelector(Settlement.AlreadySettled.selector, settlement.invoiceKey(NONCE_HASH, CHAIN));
        vm.expectRevert(err);
        _settle(NONCE_HASH, merchant, 5e18);
        vm.expectRevert(err);
        _settle(NONCE_HASH, merchant2, 5e18);
        vm.expectRevert(err);
        _settle(NONCE_HASH, merchant, 1e18);
        assertEq(token.balanceOf(merchant), 5e18);
        assertEq(token.balanceOf(merchant2), 0);
    }

    function test_settle_duplicateStillRevertsOnALaterDay() public {
        _settle(NONCE_HASH, merchant, 5e18);
        vm.warp(block.timestamp + 30 days);
        vm.expectRevert(
            abi.encodeWithSelector(Settlement.AlreadySettled.selector, settlement.invoiceKey(NONCE_HASH, CHAIN))
        );
        _settle(NONCE_HASH, merchant, 5e18);
    }

    function test_settle_wrongChainReverts() public {
        vm.prank(settler);
        vm.expectRevert(abi.encodeWithSelector(Settlement.WrongChain.selector, 56));
        settlement.settle(NONCE_HASH, 56, merchant, 5e18);
    }

    /// @dev A failed transfer must leave the invoice unpaid and retryable, not marked settled.
    function test_settle_failedTransferLeavesInvoiceUnsettled() public {
        _settle(keccak256("nonce-b"), merchant, 1e18);
        uint256 balance = token.balanceOf(address(settlement));
        vm.prank(address(settlement));
        require(token.transfer(stranger, balance));
        vm.expectRevert(
            abi.encodeWithSelector(IERC20Errors.ERC20InsufficientBalance.selector, address(settlement), 0, 5e18)
        );
        _settle(NONCE_HASH, merchant, 5e18);
        assertFalse(settlement.settled(settlement.invoiceKey(NONCE_HASH, CHAIN)));
        assertEq(settlement.paidOnDay(block.timestamp / 1 days), 1e18);

        vm.prank(stranger);
        require(token.transfer(address(settlement), balance));
        _settle(NONCE_HASH, merchant, 5e18);
        assertEq(token.balanceOf(merchant), 6e18);
    }

    function test_settle_tokenReturningFalseReverts() public {
        Settlement s = new Settlement(IERC20(address(new FalseReturningToken())), settler, owner, CAP);
        vm.prank(owner);
        s.registerMerchant(merchant);
        vm.expectRevert(abi.encodeWithSelector(SafeERC20.SafeERC20FailedOperation.selector, address(s.token())));
        vm.prank(settler);
        s.settle(NONCE_HASH, CHAIN, merchant, 1);
    }

    // --- who and whom ---

    function test_settle_onlySettler() public {
        address[3] memory callers = [owner, merchant, stranger];
        for (uint256 i = 0; i < callers.length; i++) {
            vm.prank(callers[i]);
            vm.expectRevert(abi.encodeWithSelector(Settlement.NotSettler.selector, callers[i]));
            settlement.settle(NONCE_HASH, CHAIN, merchant, 5e18);
        }
    }

    function test_settle_unregisteredMerchantReverts() public {
        vm.expectRevert(abi.encodeWithSelector(Settlement.UnknownMerchant.selector, stranger));
        _settle(NONCE_HASH, stranger, 5e18);
    }

    function test_settle_removedMerchantReverts() public {
        vm.prank(owner);
        settlement.removeMerchant(merchant);
        vm.expectRevert(abi.encodeWithSelector(Settlement.UnknownMerchant.selector, merchant));
        _settle(NONCE_HASH, merchant, 5e18);
    }

    function test_settle_zeroAmountReverts() public {
        vm.expectRevert(Settlement.ZeroAmount.selector);
        _settle(NONCE_HASH, merchant, 0);
    }

    // --- cap ---

    function test_cap_exactPassesOverRevertsAndNextDayResets() public {
        // 1_800_000_000 is 08:00 UTC: go to the last second of that day.
        vm.warp((vm.getBlockTimestamp() / 1 days + 1) * 1 days - 1);
        _settle(NONCE_HASH, merchant, 60e18);
        vm.expectRevert(abi.encodeWithSelector(Settlement.DailyCapExceeded.selector, 40e18 + 1, 40e18));
        _settle(keccak256("nonce-b"), merchant, 40e18 + 1);
        // The cap is one for the contract, not one per merchant.
        _settle(keccak256("nonce-b"), merchant2, 40e18);
        vm.expectRevert(abi.encodeWithSelector(Settlement.DailyCapExceeded.selector, 1, 0));
        _settle(keccak256("nonce-c"), merchant, 1);

        vm.warp(block.timestamp + 1);
        _settle(keccak256("nonce-c"), merchant, CAP);
        assertEq(token.balanceOf(merchant), 160e18);
    }

    /// @dev Lowering the cap below what was already paid today must refuse cleanly, not underflow.
    function test_cap_loweredBelowPaidTodayReverts() public {
        _settle(NONCE_HASH, merchant, 60e18);
        vm.prank(owner);
        settlement.setDailyCap(10e18);
        vm.expectRevert(abi.encodeWithSelector(Settlement.DailyCapExceeded.selector, 1, 0));
        _settle(keccak256("nonce-b"), merchant, 1);
    }

    function test_cap_hugeAmountReverts() public {
        _settle(NONCE_HASH, merchant, 1);
        vm.expectRevert(abi.encodeWithSelector(Settlement.DailyCapExceeded.selector, type(uint256).max, CAP - 1));
        _settle(keccak256("nonce-b"), merchant, type(uint256).max);
    }

    /// @dev Whatever the amounts, one day never pays more than the cap.
    function testFuzz_cap_neverExceededInOneDay(uint256[8] memory amounts) public {
        for (uint256 i = 0; i < amounts.length; i++) {
            uint256 amount = bound(amounts[i], 1, CAP);
            vm.prank(settler);
            try settlement.settle(bytes32(i), CHAIN, merchant, amount) {} catch {}
        }
        assertLe(token.balanceOf(merchant), CAP);
        assertEq(token.balanceOf(merchant), settlement.paidOnDay(block.timestamp / 1 days));
    }

    // --- pause ---

    function test_pause_blocksSettleUntilUnpaused() public {
        vm.prank(owner);
        settlement.pause();
        vm.expectRevert(Pausable.EnforcedPause.selector);
        _settle(NONCE_HASH, merchant, 5e18);
        vm.prank(owner);
        settlement.unpause();
        _settle(NONCE_HASH, merchant, 5e18);
        assertEq(token.balanceOf(merchant), 5e18);
    }

    // --- owner functions ---

    function test_ownerFunctions_revertForEveryoneElse() public {
        bytes[] memory calls = new bytes[](7);
        calls[0] = abi.encodeCall(Settlement.registerMerchant, (stranger));
        calls[1] = abi.encodeCall(Settlement.removeMerchant, (merchant));
        calls[2] = abi.encodeCall(Settlement.setDailyCap, (type(uint256).max));
        calls[3] = abi.encodeCall(Settlement.pause, ());
        calls[4] = abi.encodeCall(Settlement.unpause, ());
        calls[5] = abi.encodeCall(Ownable.transferOwnership, (stranger));
        calls[6] = abi.encodeCall(Ownable.renounceOwnership, ());
        address[3] memory callers = [settler, merchant, stranger];
        for (uint256 i = 0; i < callers.length; i++) {
            for (uint256 j = 0; j < calls.length; j++) {
                vm.prank(callers[i]);
                (bool ok, bytes memory ret) = address(settlement).call(calls[j]);
                assertFalse(ok);
                assertEq(ret, abi.encodeWithSelector(Ownable.OwnableUnauthorizedAccount.selector, callers[i]));
            }
        }
    }

    function test_ownerFunctions_emitEvents() public {
        vm.startPrank(owner);
        vm.expectEmit(address(settlement));
        emit Settlement.MerchantRegistered(stranger);
        settlement.registerMerchant(stranger);
        vm.expectEmit(address(settlement));
        emit Settlement.MerchantRemoved(stranger);
        settlement.removeMerchant(stranger);
        vm.expectEmit(address(settlement));
        emit Settlement.DailyCapSet(7);
        settlement.setDailyCap(7);
    }

    function test_cap_holdsFromFirstToLastSecondOfTheDay() public {
        uint256 dayStart = (vm.getBlockTimestamp() / 1 days + 1) * 1 days;
        vm.warp(dayStart);
        _settle(NONCE_HASH, merchant, CAP);
        vm.warp(dayStart + 1 days - 1);
        vm.expectRevert(abi.encodeWithSelector(Settlement.DailyCapExceeded.selector, 1, 0));
        _settle(keccak256("nonce-b"), merchant, 1);
        vm.warp(dayStart + 1 days);
        _settle(keccak256("nonce-b"), merchant, CAP);
    }

    function test_ownerFunctions_workForOwner() public {
        vm.startPrank(owner);
        settlement.registerMerchant(stranger);
        assertTrue(settlement.registered(stranger));
        settlement.removeMerchant(stranger);
        assertFalse(settlement.registered(stranger));
        settlement.setDailyCap(7);
        assertEq(settlement.dailyCap(), 7);
    }

    /// @dev Registering the settler would let a stolen hot key pay itself.
    function test_register_refusesAddressesThatMustNotBePaid() public {
        address[4] memory bad = [settler, address(0), address(settlement), address(token)];
        for (uint256 i = 0; i < bad.length; i++) {
            vm.prank(owner);
            vm.expectRevert(abi.encodeWithSelector(Settlement.InvalidMerchant.selector, bad[i]));
            settlement.registerMerchant(bad[i]);
        }
    }

    // --- settler and owner stay different keys ---

    function test_constructor_refusesSettlerEqualToOwner() public {
        vm.expectRevert(Settlement.SettlerIsOwner.selector);
        new Settlement(token, owner, owner, CAP);
    }

    function test_constructor_refusesZeroSettlerAndToken() public {
        vm.expectRevert(Settlement.ZeroAddress.selector);
        new Settlement(token, address(0), owner, CAP);
        vm.expectRevert(Settlement.ZeroAddress.selector);
        new Settlement(IERC20(address(0)), settler, owner, CAP);
    }

    function test_transferOwnership_refusesSettler() public {
        vm.prank(owner);
        vm.expectRevert(Settlement.SettlerIsOwner.selector);
        settlement.transferOwnership(settler);
    }

    function test_transferOwnership_takesTwoSteps() public {
        vm.prank(owner);
        settlement.transferOwnership(stranger);
        assertEq(settlement.owner(), owner);
        vm.prank(stranger);
        settlement.acceptOwnership();
        assertEq(settlement.owner(), stranger);
    }

    /// @dev Without an owner nobody could pause.
    function test_renounceOwnership_refused() public {
        vm.prank(owner);
        vm.expectRevert(Settlement.OwnerRequired.selector);
        settlement.renounceOwnership();
        assertEq(settlement.owner(), owner);
    }
}

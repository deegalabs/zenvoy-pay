// SPDX-License-Identifier: MIT
pragma solidity 0.8.39;

import {Ownable, Ownable2Step} from "@openzeppelin/contracts/access/Ownable2Step.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {Pausable} from "@openzeppelin/contracts/utils/Pausable.sol";

/// @title Pays each invoice to a registered merchant at most once.
/// @notice Holds the token float. The settler is the facilitator's hot key and can only call `settle`. The owner,
/// kept off the facilitator host, registers merchants, sets the daily cap and pauses. There is no upgrade path, and
/// `settle` is the only function that moves the float.
contract Settlement is Ownable2Step, Pausable {
    using SafeERC20 for IERC20;

    IERC20 public immutable token;
    /// @notice Fixed for the life of the contract: a leaked settler key is answered by pausing and redeploying.
    address public immutable settler;

    /// @notice Most that can be paid out in one UTC day, over all merchants.
    uint256 public dailyCap;
    /// @notice Amount paid out per UTC day (`block.timestamp / 1 days`).
    mapping(uint256 day => uint256 amount) public paidOnDay;
    mapping(address merchant => bool) public registered;
    /// @notice What each invoice was paid, as `paymentHash(merchant, amount)`; zero until it is paid. Before closing an
    /// invoice, compare this with the merchant and amount the invoice asks for.
    mapping(bytes32 invoiceKey => bytes32) public paymentOf;

    /// @dev Carries nothing derived from a Zcash txid: txids are public, so a hash of one could be matched.
    event Settled(bytes32 indexed invoiceKey, address indexed merchant, uint256 amount);
    event MerchantRegistered(address indexed merchant);
    event MerchantRemoved(address indexed merchant);
    event DailyCapSet(uint256 dailyCap);

    error NotSettler(address caller);
    error SettlerIsOwner();
    error WrongChain(uint256 invoiceChainId);
    error AlreadySettled(bytes32 invoiceKey);
    error UnknownMerchant(address merchant);
    error InvalidMerchant(address merchant);
    error ZeroAddress();
    error ZeroAmount();
    error DailyCapExceeded(uint256 requested, uint256 available);
    error OwnerRequired();

    constructor(IERC20 token_, address settler_, address owner_, uint256 dailyCap_) Ownable(owner_) {
        if (address(token_) == address(0) || settler_ == address(0)) revert ZeroAddress();
        if (settler_ == owner_) revert SettlerIsOwner();
        token = token_;
        settler = settler_;
        _setDailyCap(dailyCap_);
    }

    /// @param nonceHash keccak256 of the invoice nonce's bytes. The nonce itself never goes on chain.
    /// @param invoiceChainId chain id stored in the invoice, so a worker pointed at another chain reverts.
    function settle(bytes32 nonceHash, uint256 invoiceChainId, address merchant, uint256 amount)
        external
        whenNotPaused
    {
        if (msg.sender != settler) revert NotSettler(msg.sender);
        if (invoiceChainId != block.chainid) revert WrongChain(invoiceChainId);
        bytes32 key = invoiceKey(nonceHash, invoiceChainId);
        if (settled(key)) revert AlreadySettled(key);
        if (!registered[merchant]) revert UnknownMerchant(merchant);
        if (amount == 0) revert ZeroAmount();

        uint256 day = block.timestamp / 1 days;
        uint256 paid = paidOnDay[day];
        uint256 available = dailyCap > paid ? dailyCap - paid : 0;
        if (amount > available) revert DailyCapExceeded(amount, available);

        paymentOf[key] = paymentHash(merchant, amount);
        paidOnDay[day] = paid + amount;
        emit Settled(key, merchant, amount);
        token.safeTransfer(merchant, amount);
    }

    /// @notice Whether an invoice key was used, which does not say who was paid or how much: see `paymentOf`.
    function settled(bytes32 key) public view returns (bool) {
        return paymentOf[key] != bytes32(0);
    }

    function paymentHash(address merchant, uint256 amount) public pure returns (bytes32) {
        return keccak256(abi.encode(merchant, amount));
    }

    function invoiceKey(bytes32 nonceHash, uint256 invoiceChainId) public pure returns (bytes32) {
        return keccak256(abi.encode(nonceHash, invoiceChainId));
    }

    function registerMerchant(address merchant) external onlyOwner {
        // Registering the settler would let a stolen hot key pay itself. Tokens sent to the token contract are lost.
        if (merchant == address(0) || merchant == settler || merchant == address(this) || merchant == address(token)) {
            revert InvalidMerchant(merchant);
        }
        registered[merchant] = true;
        emit MerchantRegistered(merchant);
    }

    function removeMerchant(address merchant) external onlyOwner {
        registered[merchant] = false;
        emit MerchantRemoved(merchant);
    }

    function setDailyCap(uint256 dailyCap_) external onlyOwner {
        _setDailyCap(dailyCap_);
    }

    function pause() external onlyOwner {
        _pause();
    }

    function unpause() external onlyOwner {
        _unpause();
    }

    /// @dev Keeps the owner and the settler different keys after deployment too. The parent checks the caller.
    function transferOwnership(address newOwner) public override {
        if (newOwner == settler) revert SettlerIsOwner();
        super.transferOwnership(newOwner);
    }

    /// @dev Without an owner nobody could pause.
    function renounceOwnership() public view override onlyOwner {
        revert OwnerRequired();
    }

    function _setDailyCap(uint256 dailyCap_) private {
        dailyCap = dailyCap_;
        emit DailyCapSet(dailyCap_);
    }
}

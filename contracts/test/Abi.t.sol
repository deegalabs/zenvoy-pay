// SPDX-License-Identifier: MIT
pragma solidity 0.8.39;

import {Test} from "forge-std/Test.sol";

/// @notice spec/abi/Settlement.json is the interface for the Rust side. It must be the whole ABI of the contract
/// compiled here, so a function added, removed or changed fails this test until the file is regenerated. How to:
/// spec/abi/README.md.
contract AbiTest is Test {
    function test_committedAbiIsTheCompiledAbi() public view {
        bytes memory committed = _compact(vm.readFile("../spec/abi/Settlement.json"));
        string memory json = vm.readFile("out/Settlement.sol/Settlement.json");
        // With another output directory, out/ can hold an older build.
        assertEq(
            vm.parseJsonBytes(json, ".bytecode.object"),
            vm.getCode("Settlement.sol:Settlement"),
            "contracts/out is stale"
        );
        bytes memory artifact = _compact(json);
        // The delimiters pin both ends: the file is the artifact's complete "abi" value, not a part of it.
        bytes memory expected = abi.encodePacked('{"abi":', committed, ',"bytecode":');
        assertGt(committed.length, 2, "empty ABI file");
        assertGe(artifact.length, expected.length, "spec/abi/Settlement.json is out of date");
        assembly {
            mstore(artifact, mload(expected))
        }
        assertEq(keccak256(artifact), keccak256(expected), "spec/abi/Settlement.json is out of date");
    }

    /// @dev Drops spaces and line breaks outside strings, so only the content is compared. ABI strings have no escapes.
    function _compact(string memory json) internal pure returns (bytes memory out) {
        bytes memory b = bytes(json);
        out = new bytes(b.length);
        uint256 n;
        bool inString;
        for (uint256 i; i < b.length; ++i) {
            if (b[i] == '"') inString = !inString;
            if (inString || (b[i] != " " && b[i] != "\n")) out[n++] = b[i];
        }
        assembly {
            mstore(out, n)
        }
    }
}

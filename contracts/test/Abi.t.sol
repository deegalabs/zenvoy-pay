// SPDX-License-Identifier: MIT
pragma solidity 0.8.39;

import {Test} from "forge-std/Test.sol";

/// @notice The Rust side reads spec/abi/Settlement.json. It must be the whole ABI of the contract compiled here, so a
/// function added, removed or changed fails this test until the file is regenerated (command in spec/abi/README.md).
contract AbiTest is Test {
    function test_committedAbiIsTheCompiledAbi() public view {
        bytes memory committed = _compact(vm.readFile("../spec/abi/Settlement.json"));
        bytes memory artifact = _compact(vm.readFile("out/Settlement.sol/Settlement.json"));
        // The delimiters pin both ends: the file is the artifact's complete "abi" value, not a part of it.
        bytes memory expected = abi.encodePacked('{"abi":', committed, ',"bytecode":');
        assertGt(committed.length, 2, "empty ABI file");
        assertGe(artifact.length, expected.length, "spec/abi/Settlement.json is out of date");
        assembly {
            mstore(artifact, mload(expected))
        }
        assertEq(keccak256(artifact), keccak256(expected), "spec/abi/Settlement.json is out of date");
    }

    /// @dev Drops spaces and line breaks, so only the content is compared.
    function _compact(string memory json) internal pure returns (bytes memory out) {
        bytes memory b = bytes(json);
        out = new bytes(b.length);
        uint256 n;
        for (uint256 i; i < b.length; ++i) {
            if (b[i] != " " && b[i] != "\n") out[n++] = b[i];
        }
        assembly {
            mstore(out, n)
        }
    }
}

//! `ct <control|sign|load|loadhex>`, under valgrind memcheck on x86_64. Marks a throwaway key as undefined memory, so memcheck reports
//! every branch and every memory index that depends on it.
use alloy::{
    primitives::B256,
    signers::{local::PrivateKeySigner, SignerSync},
};
use k256::{elliptic_curve::ops::Invert, Scalar};

/// The valgrind client request sequence for amd64. Returns 0 outside valgrind.
#[inline(never)]
fn request(code: u64, ptr: *const u8, len: usize) -> u64 {
    let args: [u64; 6] = [code, ptr as u64, len as u64, 0, 0, 0];
    let mut result: u64 = 0;
    unsafe {
        core::arch::asm!("rol rdi, 3", "rol rdi, 13", "rol rdi, 61", "rol rdi, 51", "xchg rbx, rbx",
            inout("rdx") result, in("rax") args.as_ptr(), out("rdi") _)
    };
    result
}

const RUNNING_ON_VALGRIND: u64 = 0x1001;
const MEMCHECK: u64 = ((b'M' as u64) << 24) | ((b'C' as u64) << 16);

fn mark_secret<T: ?Sized>(t: &T) {
    request(
        MEMCHECK + 1,
        t as *const T as *const u8,
        core::mem::size_of_val(t),
    );
}

fn mark_public<T: ?Sized>(t: &T) {
    request(
        MEMCHECK + 2,
        t as *const T as *const u8,
        core::mem::size_of_val(t),
    );
}

fn main() {
    assert!(
        request(RUNNING_ON_VALGRIND, core::ptr::null(), 0) > 0,
        "not under valgrind"
    );
    let mode = std::env::args().nth(1).unwrap();
    // A constant, not a wallet key.
    let signer = PrivateKeySigner::from_bytes(&B256::repeat_byte(0x42)).unwrap();
    let scalar: &Scalar = signer.credential().as_nonzero_scalar().as_ref();
    mark_secret(scalar);
    match mode.as_str() {
        "sign" => {
            for i in 0..64u8 {
                let signature = signer.sign_hash_sync(&B256::repeat_byte(i)).unwrap();
                mark_public(&signature);
                assert!(signature.r() != signature.s());
            }
        }
        "load" => {
            let bytes = B256::repeat_byte(0x43);
            mark_secret(&bytes);
            let address = PrivateKeySigner::from_bytes(&bytes).unwrap().address();
            mark_public(&address);
            assert!(!address.is_zero());
        }
        "loadhex" => {
            let text = "43".repeat(32);
            mark_secret(text.as_str());
            let address = text.parse::<PrivateKeySigner>().unwrap().address();
            mark_public(&address);
            assert!(!address.is_zero());
        }
        // Not constant time by design: memcheck must report it.
        "control" => {
            let inverse = scalar.invert_vartime();
            mark_public(&inverse);
            assert!(bool::from(inverse.is_some()));
        }
        other => panic!("unknown mode {other}"),
    }
    println!("done {mode}");
}

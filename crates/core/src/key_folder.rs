//! The folder that carries the viewing keys from the operator's machine to the service: the names of
//! its files and the text of the birthday. `bootstrap keys` writes it and `facilitator
//! import-accounts` reads it.

/// The viewing key of the account that shops are paid through, unless they are of the evidence account.
pub const HOSTED: &str = "hosted.ufvk";
/// The viewing key of the account for the project's own evidence payments.
pub const EVIDENCE: &str = "evidence.ufvk";
/// The height the accounts are scanned from. It is written last, so a folder without it is not whole.
pub const BIRTHDAY: &str = "birthday";

/// The number of the account of [`HOSTED`]. It is part of how the key is derived, so it never changes.
pub const HOSTED_ACCOUNT: u32 = 0;
/// The number of the account of [`EVIDENCE`], with the same rule.
pub const EVIDENCE_ACCOUNT: u32 = 1;

/// The position, in each account, of the address that proves which key a file holds. No shop is to be
/// given it.
pub const CHECK_POSITION: u32 = 0;

/// Every file of the folder. It holds these and nothing else.
pub const FILES: [&str; 3] = [HOSTED, EVIDENCE, BIRTHDAY];

/// The height in `text`: decimal digits, no sign, no space, no zero in front, and above zero.
pub fn birthday(text: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(text).ok()?;
    let height: u32 = text.parse().ok()?;
    // `parse` takes a plus sign and zeros in front.
    (height > 0 && height.to_string() == text).then_some(height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_birthday_has_one_text() {
        assert_eq!(birthday(b"1"), Some(1));
        assert_eq!(birthday(b"4200000"), Some(4_200_000));
        assert_eq!(birthday(b"4294967295"), Some(u32::MAX));
        for no in [
            "",
            "0",
            "01",
            "+1",
            "-1",
            " 1",
            "1 ",
            "1\n",
            "1\r",
            "1_000",
            "0x1",
            "4294967296",
        ] {
            assert_eq!(birthday(no.as_bytes()), None, "{no:?}");
        }
        assert_eq!(birthday(&[0xff]), None);
    }
}

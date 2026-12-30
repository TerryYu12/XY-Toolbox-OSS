//! Small helpers used by more than one module.
use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};

/// A variable's trimmed value; empty counts as unset.
pub fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

pub fn sha256(data: &[u8]) -> Result<[u8; 32], String> {
    let mut digest = [0u8; 32];
    let input = u32::try_from(data.len()).map_err(|_| "data too long".to_owned())?;
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, std::ptr::null(), 0, data.as_ptr(), input, digest.as_mut_ptr(), 32) };
    if status == 0 { Ok(digest) } else { Err(format!("BCryptHash failed: 0x{status:08X}")) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn known_digest() {
        let hex = |d: [u8; 32]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(super::sha256(b"abc").unwrap()), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hex(super::sha256(b"").unwrap()), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }
}

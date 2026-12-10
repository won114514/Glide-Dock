//! Windows DPAPI current-user encryption and PKCE / CSPRNG helpers.

use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom, CRYPT_INTEGER_BLOB,
    CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::PCWSTR;

/// Encrypts `plaintext` with Windows DPAPI bound to the current Windows user account.
pub fn protect_current_user(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len()).map_err(|_| "输入数据过长".to_string())?,
        pbData: plaintext.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|error| format!("DPAPI 加密失败：{error}"))?;
    }
    if output.pbData.is_null() || output.cbData == 0 {
        return Err("DPAPI 未返回有效密文".into());
    }
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let out = slice.to_vec();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
    }
    Ok(out)
}

/// Decrypts DPAPI ciphertext created for the current Windows user account.
pub fn unprotect_current_user(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    if ciphertext.is_empty() {
        return Err("DPAPI 密文为空".into());
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(ciphertext.len()).map_err(|_| "密文数据过长".to_string())?,
        pbData: ciphertext.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|error| format!("DPAPI 解密失败：{error}"))?;
    }
    if output.pbData.is_null() {
        return Err("DPAPI 未返回明文指针".into());
    }
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let out = slice.to_vec();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
    }
    Ok(out)
}

/// Fills a vector of `len` cryptographically strong random bytes via CNG `BCryptGenRandom`.
pub fn random_bytes(len: usize) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; len];
    if len == 0 {
        return Ok(buf);
    }
    let status = unsafe {
        BCryptGenRandom(
            Some(BCRYPT_ALG_HANDLE::default()),
            &mut buf,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status.0 < 0 {
        return Err(format!("随机数生成失败：NTSTATUS 0x{:08x}", status.0));
    }
    Ok(buf)
}

/// Encodes raw bytes as unpadded Base64URL (`[A-Za-z0-9_-]`).
#[must_use]
pub fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        }
    }
    out
}

/// Computes the RFC 7636 PKCE S256 challenge (`BASE64URL(SHA256(verifier))`).
#[must_use]
pub fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64url_encode(&digest)
}

/// Generates a `(code_verifier, code_challenge, state)` tuple for desktop OAuth PKCE.
pub fn generate_pkce_pair() -> Result<(String, String, String), String> {
    let verifier_bytes = random_bytes(32)?;
    let state_bytes = random_bytes(18)?;
    let verifier = base64url_encode(&verifier_bytes);
    let challenge = pkce_s256_challenge(&verifier);
    let state = base64url_encode(&state_bytes);
    Ok((verifier, challenge, state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrips_secret_bytes() {
        let secret = b"gdd_test_desktop_token_payload_123456";
        let encrypted = protect_current_user(secret).expect("dpapi protect");
        assert_ne!(encrypted.as_slice(), secret);
        let decrypted = unprotect_current_user(&encrypted).expect("dpapi unprotect");
        assert_eq!(decrypted.as_slice(), secret);
    }

    #[test]
    fn pkce_s256_matches_rfc7636_appendix_b() {
        // RFC 7636 Appendix B standard test vector
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected_challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_s256_challenge(verifier), expected_challenge);
    }

    #[test]
    fn random_pkce_pair_has_valid_lengths() {
        let (verifier, challenge, state) = generate_pkce_pair().expect("pkce pair");
        assert_eq!(verifier.len(), 43);
        assert_eq!(challenge.len(), 43);
        assert_eq!(state.len(), 24);
        assert_eq!(pkce_s256_challenge(&verifier), challenge);
    }
}

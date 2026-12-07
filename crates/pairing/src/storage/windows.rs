use crate::{MAX_IDENTITY_BYTES, PairingError, data_dir, read_limited, write_new};
use std::{fs, io, path::PathBuf, ptr, slice};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};
use zeroize::{Zeroize, Zeroizing};

const MAX_PROTECTED_BYTES: usize = 16 * 1024;

pub(crate) fn load() -> Result<Option<Zeroizing<Vec<u8>>>, PairingError> {
    read_limited(&identity_path()?, MAX_PROTECTED_BYTES as u64)?
        .map(|encrypted| transform(&encrypted, Operation::Decrypt))
        .transpose()
}

pub(crate) fn create(record: &[u8]) -> Result<bool, PairingError> {
    let directory = data_dir()?;
    fs::create_dir_all(&directory)?;
    let encrypted = transform(record, Operation::Encrypt)?;
    match write_new(&identity_path()?, &encrypted) {
        Ok(()) => Ok(true),
        Err(PairingError::AlreadyExists) => Ok(false),
        Err(error) => Err(error),
    }
}

fn identity_path() -> Result<PathBuf, PairingError> {
    Ok(data_dir()?.join("identity.dpapi"))
}

enum Operation {
    Encrypt,
    Decrypt,
}

fn transform(input: &[u8], operation: Operation) -> Result<Zeroizing<Vec<u8>>, PairingError> {
    if input.is_empty() {
        return Err(PairingError::InvalidRecord);
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(input.len()).map_err(|_| PairingError::TooLarge)?,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut result = LocalBlob(CRYPT_INTEGER_BLOB::default());
    // SAFETY: DPAPI reads the input blob and allocates the resulting blob using LocalAlloc.
    // Omit optional entropy, prompts and machine flags to use the current user's protection.
    let (success, bound) = unsafe {
        match operation {
            Operation::Encrypt => (
                CryptProtectData(
                    &input,
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut result.0,
                ),
                MAX_PROTECTED_BYTES,
            ),
            Operation::Decrypt => (
                CryptUnprotectData(
                    &input,
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut result.0,
                ),
                MAX_IDENTITY_BYTES,
            ),
        }
    };
    if success == 0 {
        return Err(PairingError::Dpapi(io::Error::last_os_error()));
    }
    let size = result.0.cbData as usize;
    if result.0.pbData.is_null() || size == 0 {
        return Err(PairingError::InvalidRecord);
    }
    if size > bound {
        return Err(PairingError::TooLarge);
    }
    // SAFETY: A successful DPAPI call returned a live allocation of at least cbData bytes.
    let output = unsafe { slice::from_raw_parts(result.0.pbData, size) };
    Ok(Zeroizing::new(output.to_vec()))
}

struct LocalBlob(CRYPT_INTEGER_BLOB);

impl Drop for LocalBlob {
    fn drop(&mut self) {
        if !self.0.pbData.is_null() {
            // SAFETY: This exclusively owned buffer was allocated by DPAPI, which
            // requires the caller to release it with LocalFree.
            unsafe {
                slice::from_raw_parts_mut(self.0.pbData, self.0.cbData as usize).zeroize();
                LocalFree(self.0.pbData.cast());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marshals_dpapi_round_trip_under_the_current_windows_user() {
        let input = b"Local Display native DPAPI test";
        let encrypted = transform(input, Operation::Encrypt).unwrap();
        assert_ne!(encrypted.as_slice(), input);
        let decrypted = transform(&encrypted, Operation::Decrypt).unwrap();
        assert_eq!(decrypted.as_slice(), input);
    }
}

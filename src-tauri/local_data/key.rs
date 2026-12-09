use std::fs;
use std::io::Write;
use std::path::Path;

use zeroize::Zeroizing;

use super::StartupError;

// Never Debug/Serialize: the key must remain inside the native storage layer.
pub struct ProtectedKey(Zeroizing<[u8; 32]>);

impl ProtectedKey {
    pub fn load(path: &Path) -> Result<Option<Self>, StartupError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(StartupError::Key),
        };
        if bytes.len() > 16_384 {
            return Err(StartupError::Key);
        }
        let plain = unprotect(&bytes)?;
        let array: [u8; 32] = plain.as_slice().try_into().map_err(|_| StartupError::Key)?;
        Ok(Some(Self(Zeroizing::new(array))))
    }

    pub fn generate_and_store(path: &Path) -> Result<Self, StartupError> {
        let mut bytes = Zeroizing::new([0; 32]);
        getrandom::fill(bytes.as_mut()).map_err(|_| StartupError::Key)?;
        let protected = protect(bytes.as_ref())?;
        // A crash can leave no key, never a partial key or an overwritten old key.
        let directory = path.parent().ok_or(StartupError::Key)?;
        let mut file = tempfile::NamedTempFile::new_in(directory).map_err(|_| StartupError::Key)?;
        file.write_all(&protected)
            .and_then(|_| file.as_file().sync_all())
            .map_err(|_| StartupError::Key)?;
        file.persist_noclobber(path)
            .map_err(|_| StartupError::Key)?;
        Ok(Self(bytes))
    }

    pub(super) fn raw_key(&self) -> Zeroizing<String> {
        use std::fmt::Write as _;
        let mut text = Zeroizing::new(String::with_capacity(67));
        text.push_str("x'");
        for byte in self.0.iter() {
            write!(&mut *text, "{byte:02x}").expect("string formatting");
        }
        text.push('\'');
        text
    }

    #[cfg(test)]
    pub(super) fn test_key(value: u8) -> Self {
        Self(Zeroizing::new([value; 32]))
    }
}

#[cfg(windows)]
fn crypt(bytes: &[u8], encrypt: bool) -> Result<Zeroizing<Vec<u8>>, StartupError> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into().map_err(|_| StartupError::Key)?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // DPAPI allocates output; copy it into zeroizing memory then clear/free that buffer.
    let ok = unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 {
        return Err(StartupError::Key);
    }
    let result = unsafe {
        let slice = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let result = Zeroizing::new(slice.to_vec());
        use zeroize::Zeroize;
        slice.zeroize();
        LocalFree(output.pbData.cast());
        result
    };
    Ok(result)
}
#[cfg(windows)]
pub(crate) fn protect(bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>, StartupError> {
    crypt(bytes, true)
}
#[cfg(windows)]
pub(crate) fn unprotect(bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>, StartupError> {
    crypt(bytes, false)
}
#[cfg(not(windows))]
fn protect(_: &[u8]) -> Result<Zeroizing<Vec<u8>>, StartupError> {
    Err(StartupError::Unsupported)
}
#[cfg(not(windows))]
fn unprotect(_: &[u8]) -> Result<Zeroizing<Vec<u8>>, StartupError> {
    Err(StartupError::Unsupported)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn dpapi_roundtrip_rejects_damage_and_never_replaces_a_key() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("key");
        assert!(ProtectedKey::load(&path).unwrap().is_none());
        let key = ProtectedKey::generate_and_store(&path).unwrap();
        let loaded = ProtectedKey::load(&path).unwrap().unwrap();
        assert_eq!(key.0.as_ref(), loaded.0.as_ref());
        let original = fs::read(&path).unwrap();
        assert!(!original.windows(32).any(|bytes| bytes == key.0.as_ref()));
        assert!(ProtectedKey::generate_and_store(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        let mut corrupt = original;
        corrupt[0] ^= 128;
        fs::write(&path, corrupt).unwrap();
        assert!(ProtectedKey::load(&path).is_err());
    }
}

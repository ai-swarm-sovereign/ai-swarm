//! CSPRNG `WorkReceipt` Ed25519 signing-key loading and restricted-permission
//! atomic persistence (`<identity_dir>/receipt-signing.key`).
//!
//! Ephemeral in-memory nodes (without `identity_dir`) generate a fresh 32-byte
//! OS CSPRNG seed per startup. Persistent nodes store the 32-byte seed atomically
//! with `0o600` permissions on Unix and a protected owner/SYSTEM/Administrators
//! DACL on Windows, wrapping intermediate seed buffers in [`Zeroizing`].

use crate::discovery::{DiscoveryError, Result as DiscoveryResult};
use ed25519_dalek::SigningKey;
use std::io::{self, Write};
use std::path::Path;
use zeroize::Zeroizing;

/// Filename under `identity_dir` storing the 32-byte Ed25519 seed for `WorkReceipt`s.
pub(super) const RECEIPT_SIGNING_KEY_FILE: &str = "receipt-signing.key";
const RECEIPT_KEY_LEN: usize = 32;

/// Load the persistent `WorkReceipt` Ed25519 signing key from `<identity_dir>/receipt-signing.key`,
/// or generate and atomically persist a new 32-byte CSPRNG key when missing.
/// When `identity_dir` is `None`, generates an ephemeral CSPRNG key in memory.
pub(super) fn load_or_create_receipt_signing_key(
    identity_dir: Option<&Path>,
) -> DiscoveryResult<SigningKey> {
    let Some(dir) = identity_dir else {
        let seed = generate_csprng_seed()?;
        return Ok(SigningKey::from_bytes(&seed));
    };

    let key_path = dir.join(RECEIPT_SIGNING_KEY_FILE);
    match std::fs::symlink_metadata(&key_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(DiscoveryError::Transport(format!(
                    "receipt signing key path {} must be a regular file",
                    key_path.display()
                )));
            }
            let bytes = Zeroizing::new(std::fs::read(&key_path).map_err(|e| {
                DiscoveryError::Transport(format!(
                    "reading receipt signing key {}: {e}",
                    key_path.display()
                ))
            })?);
            if bytes.len() != RECEIPT_KEY_LEN {
                return Err(DiscoveryError::Transport(format!(
                    "invalid receipt signing key length in {}: expected {RECEIPT_KEY_LEN} bytes, got {}",
                    key_path.display(),
                    bytes.len()
                )));
            }
            let mut seed = Zeroizing::new([0u8; RECEIPT_KEY_LEN]);
            seed.copy_from_slice(&bytes);
            Ok(SigningKey::from_bytes(&seed))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let seed = generate_csprng_seed()?;
            write_secret_file_atomic(&key_path, &*seed).map_err(|e| {
                DiscoveryError::Transport(format!(
                    "writing receipt signing key {}: {e}",
                    key_path.display()
                ))
            })?;
            Ok(SigningKey::from_bytes(&seed))
        }
        Err(err) => Err(DiscoveryError::Transport(format!(
            "inspecting receipt signing key {}: {err}",
            key_path.display()
        ))),
    }
}

fn generate_csprng_seed() -> DiscoveryResult<Zeroizing<[u8; RECEIPT_KEY_LEN]>> {
    let mut seed = Zeroizing::new([0u8; RECEIPT_KEY_LEN]);
    getrandom::getrandom(&mut *seed).map_err(|e| {
        DiscoveryError::Transport(format!(
            "generating WorkReceipt signing key via CSPRNG: {e}"
        ))
    })?;
    Ok(seed)
}

/// Write `bytes` atomically via a `.part` sibling file with restricted permissions
/// (`0o600` on Unix; protected owner + SYSTEM + Administrators DACL on Windows).
pub(super) fn write_secret_file_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure_secret_parent_dir(parent)?;
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(RECEIPT_SIGNING_KEY_FILE);
    let part_path = path.with_file_name(format!("{file_name}.part"));

    let write_res = write_part_file(&part_path, bytes);
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&part_path);
        return Err(err);
    }

    if let Err(err) = std::fs::rename(&part_path, path) {
        let _ = std::fs::remove_file(&part_path);
        return Err(err);
    }
    Ok(())
}

fn ensure_secret_parent_dir(parent: &Path) -> io::Result<()> {
    if parent.exists() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(parent)
    }
}

#[cfg(unix)]
fn write_part_file(part_path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(part_path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(windows)]
fn write_part_file(part_path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_WRITE, WRITE_DAC};
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .access_mode(FILE_GENERIC_WRITE | WRITE_DAC)
        .open(part_path)?;
    // Apply the protected owner-only DACL on the open handle before writing secret bytes.
    win_acl::restrict_file_handle_to_owner(&file)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn write_part_file(part_path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(part_path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(windows)]
pub(super) mod win_acl {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{
        CloseHandle, LocalFree, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE, HLOCAL,
    };
    use windows_sys::Win32::Security::Authorization::{
        SetEntriesInAclW, SetSecurityInfo, EXPLICIT_ACCESS_W, NO_MULTIPLE_TRUSTEE, SET_ACCESS,
        SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_TYPE,
        TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        CreateWellKnownSid, EqualSid, GetTokenInformation, TokenUser, WinBuiltinAdministratorsSid,
        WinLocalSystemSid, ACL, DACL_SECURITY_INFORMATION, NO_INHERITANCE,
        PROTECTED_DACL_SECURITY_INFORMATION, PSID, SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct OwnedLocalAcl(*mut ACL);
    impl Drop for OwnedLocalAcl {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0 as HLOCAL);
                }
            }
        }
    }

    pub(super) fn current_process_owner_sid() -> io::Result<Vec<u8>> {
        let mut token_raw: HANDLE = null_mut();
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token_raw) };
        if opened == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle(token_raw);

        let mut needed: u32 = 0;
        unsafe {
            GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut needed);
        }
        let last_err = io::Error::last_os_error();
        if needed == 0 || last_err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            return Err(last_err);
        }

        let mut token_buf = vec![0u8; needed as usize];
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                token_buf.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(token_buf)
    }

    pub(super) fn restrict_file_handle_to_owner(file: &std::fs::File) -> io::Result<()> {
        let handle = file.as_raw_handle() as HANDLE;
        let token_buf = current_process_owner_sid()?;
        // SAFETY: GetTokenInformation(TokenUser) populated a valid TOKEN_USER prefix in token_buf.
        let token_user = unsafe { &*(token_buf.as_ptr() as *const TOKEN_USER) };
        let owner_sid: PSID = token_user.User.Sid;

        let mut sys_sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
        let mut sys_sid_len = SECURITY_MAX_SID_SIZE;
        let ok_sys = unsafe {
            CreateWellKnownSid(
                WinLocalSystemSid,
                null_mut(),
                sys_sid.as_mut_ptr() as PSID,
                &mut sys_sid_len,
            )
        };
        if ok_sys == 0 {
            return Err(io::Error::last_os_error());
        }
        let sys_sid_ptr = sys_sid.as_mut_ptr() as PSID;

        let mut admin_sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
        let mut admin_sid_len = SECURITY_MAX_SID_SIZE;
        let ok_admin = unsafe {
            CreateWellKnownSid(
                WinBuiltinAdministratorsSid,
                null_mut(),
                admin_sid.as_mut_ptr() as PSID,
                &mut admin_sid_len,
            )
        };
        if ok_admin == 0 {
            return Err(io::Error::last_os_error());
        }
        let admin_sid_ptr = admin_sid.as_mut_ptr() as PSID;

        let mut entries = Vec::with_capacity(3);
        entries.push(explicit_access_for_sid(owner_sid, TRUSTEE_IS_USER));
        if unsafe { EqualSid(owner_sid, sys_sid_ptr) } == 0 {
            entries.push(explicit_access_for_sid(
                sys_sid_ptr,
                TRUSTEE_IS_WELL_KNOWN_GROUP,
            ));
        }
        if unsafe { EqualSid(owner_sid, admin_sid_ptr) } == 0 {
            entries.push(explicit_access_for_sid(
                admin_sid_ptr,
                TRUSTEE_IS_WELL_KNOWN_GROUP,
            ));
        }

        let mut new_acl: *mut ACL = null_mut();
        let acl_status = unsafe {
            SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), null(), &mut new_acl)
        };
        if acl_status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(acl_status as i32));
        }
        let _acl_guard = OwnedLocalAcl(new_acl);

        let sec_status = unsafe {
            SetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                new_acl,
                null_mut(),
            )
        };
        if sec_status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(sec_status as i32));
        }
        Ok(())
    }

    fn explicit_access_for_sid(sid: PSID, trustee_type: TRUSTEE_TYPE) -> EXPLICIT_ACCESS_W {
        EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_ALL_ACCESS,
            grfAccessMode: SET_ACCESS,
            grfInheritance: NO_INHERITANCE,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: null_mut(),
                MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: trustee_type,
                ptstrName: sid as windows_sys::core::PWSTR,
            },
        }
    }
}

#[cfg(test)]
#[path = "receipt_key_tests.rs"]
mod tests;

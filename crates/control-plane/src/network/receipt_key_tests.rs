use super::*;
use crate::network::tests::{fast_cfg, start_with};
use ed25519_dalek::SigningKey;
use protocol::{LayerRange, SessionId, WorkReceipt};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("harmony-{label}-{}-{nanos}", std::process::id()))
}

#[test]
fn ephemeral_keys_are_non_deterministic_and_not_derived_from_peer_id_and_addr() {
    let key_a = load_or_create_receipt_signing_key(None).expect("ephemeral key A");
    let key_b = load_or_create_receipt_signing_key(None).expect("ephemeral key B");
    assert_ne!(
        key_a.verifying_key().to_bytes(),
        key_b.verifying_key().to_bytes(),
        "ephemeral CSPRNG keys must differ across calls"
    );
}

#[tokio::test]
async fn work_receipt_key_does_not_match_sha256_peer_id_and_listen_addr() {
    let cfg = fast_cfg();
    let configured_addr = cfg.listen_addr.to_string();
    let net = start_with(cfg).await;
    let bound_addr = net.local_addr().expect("bound addr").to_string();

    for addr_candidate in [configured_addr.as_str(), bound_addr.as_str()] {
        let mut hasher = Sha256::new();
        hasher.update(net.local_peer_id().as_bytes());
        hasher.update(addr_candidate.as_bytes());
        let legacy_seed: [u8; 32] = hasher.finalize().into();
        let legacy_forged_key = SigningKey::from_bytes(&legacy_seed);
        assert_ne!(
            legacy_forged_key.verifying_key().to_bytes(),
            net.receipt_verifying_key.to_bytes(),
            "WorkReceipt verifying key must never match predictable Sha256(peer_id || {addr_candidate})"
        );

        let mut forged = WorkReceipt::unsigned(
            "victim-peer".to_string(),
            SessionId(99),
            LayerRange { start: 0, end: 8 },
            42,
            1_700_000_000_000,
        );
        forged.sign(&legacy_forged_key);
        assert!(
            !net.verify_work_receipt(&forged),
            "receipt forged with legacy Sha256(peer_id || listen_addr) seed must fail verification"
        );
    }

    net.shutdown().await;
}

#[tokio::test]
async fn persistent_receipt_signing_key_reloads_across_restarts_with_restricted_permissions() {
    let dir = unique_temp_dir("receipt-key-persist");
    let _ = std::fs::remove_dir_all(&dir);

    let mut cfg1 = fast_cfg();
    cfg1.transport.identity_dir = Some(dir.clone());
    let net1 = start_with(cfg1).await;
    let vk1 = net1.work_receipt_verifying_key_hex();
    let key_path = dir.join(RECEIPT_SIGNING_KEY_FILE);
    assert!(
        key_path.is_file(),
        "receipt-signing.key should be persisted"
    );
    assert_eq!(
        std::fs::metadata(&key_path).expect("key metadata").len(),
        32,
        "persisted key must be exactly 32 bytes"
    );
    assert!(
        !dir.join(format!("{RECEIPT_SIGNING_KEY_FILE}.part"))
            .exists(),
        "atomic .part staging file must not remain after rename"
    );
    assert_restricted_permissions(&key_path);

    let mut signed = WorkReceipt::unsigned(
        "worker-1".to_string(),
        SessionId(7),
        LayerRange { start: 0, end: 4 },
        10,
        1_700_000_000_001,
    );
    signed.sign(&net1.receipt_signing_key);
    net1.shutdown().await;

    let mut cfg2 = fast_cfg();
    cfg2.transport.identity_dir = Some(dir.clone());
    let net2 = start_with(cfg2).await;
    assert_eq!(
        vk1,
        net2.work_receipt_verifying_key_hex(),
        "restarted node must reload the exact same receipt signing key"
    );
    assert!(
        net2.verify_work_receipt(&signed),
        "restarted node must verify receipts signed before restart"
    );
    net2.shutdown().await;

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_corrupted_length_and_symlink_receipt_signing_key() {
    let dir = unique_temp_dir("receipt-key-invalid");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let key_path = dir.join(RECEIPT_SIGNING_KEY_FILE);
    std::fs::write(&key_path, b"too-short").expect("write short key");
    let err = load_or_create_receipt_signing_key(Some(&dir))
        .expect_err("short key file must fail cleanly");
    assert!(
        err.to_string()
            .contains("invalid receipt signing key length"),
        "unexpected error: {err}"
    );

    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(&key_path);
        let outside = dir.join("outside.key");
        std::fs::write(&outside, [0xAAu8; 32]).expect("write target");
        std::os::unix::fs::symlink(&outside, &key_path).expect("create symlink");
        let sym_err = load_or_create_receipt_signing_key(Some(&dir))
            .expect_err("symlink key file must be rejected");
        assert!(
            sym_err.to_string().contains("regular file"),
            "unexpected error: {sym_err}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
fn assert_restricted_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)
        .expect("unix metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        mode, 0o600,
        "receipt-signing.key must have 0600 permissions, got {mode:o}"
    );
}

#[cfg(windows)]
fn assert_restricted_permissions(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HLOCAL};
    use windows_sys::Win32::Security::Authorization::{
        GetExplicitEntriesFromAclW, GetNamedSecurityInfoW, EXPLICIT_ACCESS_W, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        CreateWellKnownSid, EqualSid, GetSecurityDescriptorControl, WinBuiltinAdministratorsSid,
        WinLocalSystemSid, ACL, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        SECURITY_MAX_SID_SIZE, SE_DACL_PROTECTED, TOKEN_USER,
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut dacl: *mut ACL = null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        )
    };
    assert_eq!(status, ERROR_SUCCESS, "GetNamedSecurityInfoW failed");
    assert!(!sd.is_null());
    assert!(!dacl.is_null());

    let mut control: u16 = 0;
    let mut revision: u32 = 0;
    let ok_ctrl = unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) };
    assert_ne!(ok_ctrl, 0, "GetSecurityDescriptorControl failed");
    assert_ne!(
        control & SE_DACL_PROTECTED,
        0,
        "receipt-signing.key DACL must disable inherited permissions (SE_DACL_PROTECTED)"
    );

    let mut count: u32 = 0;
    let mut entries: *mut EXPLICIT_ACCESS_W = null_mut();
    let entries_status = unsafe { GetExplicitEntriesFromAclW(dacl, &mut count, &mut entries) };
    assert_eq!(
        entries_status, ERROR_SUCCESS,
        "GetExplicitEntriesFromAclW failed"
    );

    let token_buf = win_acl::current_process_owner_sid().expect("current process owner SID");
    let owner_sid = unsafe { (*(token_buf.as_ptr() as *const TOKEN_USER)).User.Sid };

    let mut sys_sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut sys_len = SECURITY_MAX_SID_SIZE;
    assert_ne!(
        unsafe {
            CreateWellKnownSid(
                WinLocalSystemSid,
                null_mut(),
                sys_sid.as_mut_ptr() as PSID,
                &mut sys_len,
            )
        },
        0
    );
    let mut admin_sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut admin_len = SECURITY_MAX_SID_SIZE;
    assert_ne!(
        unsafe {
            CreateWellKnownSid(
                WinBuiltinAdministratorsSid,
                null_mut(),
                admin_sid.as_mut_ptr() as PSID,
                &mut admin_len,
            )
        },
        0
    );

    let slice = unsafe { std::slice::from_raw_parts(entries, count as usize) };
    assert!(!slice.is_empty(), "DACL must contain explicit owner ACE");
    for ea in slice {
        let sid = ea.Trustee.ptstrName as PSID;
        let allowed = unsafe {
            EqualSid(sid, owner_sid) != 0
                || EqualSid(sid, sys_sid.as_mut_ptr() as PSID) != 0
                || EqualSid(sid, admin_sid.as_mut_ptr() as PSID) != 0
        };
        assert!(
            allowed,
            "unexpected trustee SID present in receipt-signing.key DACL"
        );
    }

    unsafe {
        if !entries.is_null() {
            LocalFree(entries as HLOCAL);
        }
        LocalFree(sd as HLOCAL);
    }
}

#[cfg(not(any(unix, windows)))]
fn assert_restricted_permissions(_path: &Path) {}

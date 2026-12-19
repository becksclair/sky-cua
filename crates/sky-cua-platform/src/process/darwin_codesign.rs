//! macOS Security.framework code-signature verification for `Sky CUA Service.app`
//! and the live daemon behind its Unix socket.

use std::ffi::{CStr, c_char, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;

use super::MACOS_SERVICE;

/// Stable bundle identifier for persistently signed `Sky CUA Service.app` builds.
pub const DARWIN_SERVICE_BUNDLE_ID: &str = "com.heliasar.sky-cua.service";
/// Bundle identifier for local ad-hoc `Sky CUA Service.app` builds.
pub const DARWIN_LOCAL_SERVICE_BUNDLE_ID: &str = "com.heliasar.sky-cua.service.local";
/// Pre-0.12.21 local ad-hoc bundle identifier, recognized only when replacing a
/// stale daemon during an in-place upgrade.
const LEGACY_LOCAL_SERVICE_BUNDLE_ID: &str = "com.github.becksclair.sky-cua.service.local";

/// Codesign requirement for persistently signed `Sky CUA Service.app` builds.
///
/// Accepts Apple-anchored Developer ID Application (`1.2.840.113635.100.6.2.6` +
/// `1.2.840.113635.100.6.1.13`) and Apple Development (`1.2.840.113635.100.6.2.1` +
/// `1.2.840.113635.100.6.1.12`) certificates with an Organizational Unit (Team ID).
const PERSISTENT_SERVICE_REQUIREMENT: &str = r#"identifier "com.heliasar.sky-cua.service" and anchor apple generic and ((certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists) or (certificate 1[field.1.2.840.113635.100.6.2.1] exists and certificate leaf[field.1.2.840.113635.100.6.1.12] exists)) and certificate leaf[subject.OU] exists"#;

const LOCAL_SERVICE_REQUIREMENT: &str = r#"identifier "com.heliasar.sky-cua.service.local""#;
const LEGACY_LOCAL_SERVICE_REQUIREMENT: &str =
    r#"identifier "com.github.becksclair.sky-cua.service.local""#;

type OSStatus = i32;
type SecCSFlags = u32;
type CFIndex = isize;
type CFTypeRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFStringRef = *const c_void;
type CFURLRef = *const c_void;
type CFNumberRef = *const c_void;
type CFDictionaryRef = *const c_void;
type SecStaticCodeRef = *const c_void;
type SecCodeRef = *const c_void;
type SecRequirementRef = *const c_void;

const ERR_SEC_SUCCESS: OSStatus = 0;
const ERR_SEC_CS_STATIC_CODE_CHANGED: OSStatus = -67034;
const K_SEC_CS_DEFAULT_FLAGS: SecCSFlags = 0;
const K_SEC_CS_SIGNING_INFORMATION: SecCSFlags = 1 << 1;
const K_SEC_CS_STRICT_VALIDATE: SecCSFlags = 1 << 4;
const K_SEC_CS_NO_NETWORK_ACCESS: SecCSFlags = 1 << 29;
const K_CF_NUMBER_SINT32_TYPE: CFIndex = 3;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

/// macOS `csops(2)` operation codes (`<System/sys/codesign.h>`).
const CS_OPS_STATUS: u32 = 0;
const CS_OPS_IDENTITY: u32 = 11;
const CS_OPS_TEAMID: u32 = 14;
/// Kernel code-signature status bits (`<System/sys/codesign.h>`).
const CS_VALID: u32 = 0x0000_0001;
const CS_ADHOC: u32 = 0x0000_0002;

unsafe extern "C" {
    fn csops(pid: libc::pid_t, ops: u32, useraddr: *mut c_void, usersize: libc::size_t) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;

    fn CFRelease(cf: CFTypeRef);
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: CFAllocatorRef,
        buffer: *const u8,
        buf_len: CFIndex,
        is_directory: u8,
    ) -> CFURLRef;
    fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: u32,
        is_external_representation: u8,
    ) -> CFStringRef;
    fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> u8;
    fn CFNumberCreate(
        allocator: CFAllocatorRef,
        the_type: CFIndex,
        value_ptr: *const c_void,
    ) -> CFNumberRef;
    fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        num_values: CFIndex,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecGuestAttributePid: CFStringRef;
    static kSecCodeInfoIdentifier: CFStringRef;
    static kSecCodeInfoTeamIdentifier: CFStringRef;

    fn SecStaticCodeCreateWithPath(
        path: CFURLRef,
        flags: SecCSFlags,
        static_code: *mut SecStaticCodeRef,
    ) -> OSStatus;
    fn SecStaticCodeCheckValidity(
        static_code: SecStaticCodeRef,
        flags: SecCSFlags,
        requirement: SecRequirementRef,
    ) -> OSStatus;
    fn SecCodeCopyGuestWithAttributes(
        host: SecCodeRef,
        attributes: CFDictionaryRef,
        flags: SecCSFlags,
        guest: *mut SecCodeRef,
    ) -> OSStatus;
    fn SecCodeCheckValidity(
        code: SecCodeRef,
        flags: SecCSFlags,
        requirement: SecRequirementRef,
    ) -> OSStatus;
    fn SecCodeCopyDesignatedRequirement(
        code: SecStaticCodeRef,
        flags: SecCSFlags,
        requirement: *mut SecRequirementRef,
    ) -> OSStatus;
    fn SecCodeCopySigningInformation(
        code: SecStaticCodeRef,
        flags: SecCSFlags,
        information: *mut CFDictionaryRef,
    ) -> OSStatus;
    fn SecRequirementCreateWithString(
        text: CFStringRef,
        flags: SecCSFlags,
        requirement: *mut SecRequirementRef,
    ) -> OSStatus;
    fn SecRequirementCopyString(
        requirement: SecRequirementRef,
        flags: SecCSFlags,
        text: *mut CFStringRef,
    ) -> OSStatus;
}

struct CfOwned(CFTypeRef);

impl CfOwned {
    fn from_retained(ptr: CFTypeRef) -> Option<Self> {
        if ptr.is_null() { None } else { Some(Self(ptr)) }
    }

    fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for CfOwned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is a retained CoreFoundation object owned by this handle.
            unsafe { CFRelease(self.0) };
        }
    }
}

fn cf_string(text: &str) -> Result<CfOwned, String> {
    let bytes = text.as_bytes();
    // SAFETY: `bytes` points to valid UTF-8 for `bytes.len()` bytes.
    let raw = unsafe {
        CFStringCreateWithBytes(
            ptr::null(),
            bytes.as_ptr(),
            bytes.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    };
    CfOwned::from_retained(raw).ok_or_else(|| "failed to allocate CFString".to_string())
}

fn read_cf_string(raw: CFStringRef) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is a valid non-null CFStringRef.
    let len = unsafe { CFStringGetLength(raw) };
    // SAFETY: `len` is the UTF-16 length of `raw`.
    let max_size = unsafe { CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) };
    if max_size < 0 {
        return None;
    }
    let mut buffer = vec![0_u8; (max_size as usize).saturating_add(1)];
    // SAFETY: `buffer` has space for `buffer.len()` bytes including NUL terminator.
    let ok = unsafe {
        CFStringGetCString(
            raw,
            buffer.as_mut_ptr().cast::<c_char>(),
            buffer.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
        )
    };
    if ok == 0 {
        return None;
    }
    CStr::from_bytes_until_nul(&buffer)
        .ok()
        .map(|text| text.to_string_lossy().into_owned())
}

fn compile_requirement(text: &str) -> Result<CfOwned, String> {
    let cf_text = cf_string(text)?;
    let mut req: SecRequirementRef = ptr::null();
    // SAFETY: `cf_text` is a valid CFStringRef and `req` is a valid out-pointer.
    let status = unsafe {
        SecRequirementCreateWithString(cf_text.as_ptr(), K_SEC_CS_DEFAULT_FLAGS, &raw mut req)
    };
    if status != ERR_SEC_SUCCESS {
        return Err(format!("SecRequirementCreateWithString failed ({status})"));
    }
    CfOwned::from_retained(req)
        .ok_or_else(|| "SecRequirementCreateWithString returned null".to_string())
}

fn copy_signing_info(code: SecStaticCodeRef) -> Result<(String, Option<String>), String> {
    let mut info: CFDictionaryRef = ptr::null();
    // SAFETY: `code` is a valid SecStaticCodeRef/SecCodeRef and `info` is a valid out-pointer.
    let status =
        unsafe { SecCodeCopySigningInformation(code, K_SEC_CS_SIGNING_INFORMATION, &raw mut info) };
    if status != ERR_SEC_SUCCESS {
        return Err(format!("SecCodeCopySigningInformation failed ({status})"));
    }
    let info = CfOwned::from_retained(info)
        .ok_or_else(|| "SecCodeCopySigningInformation returned null".to_string())?;
    // SAFETY: `info` is a valid CFDictionaryRef and the keys are system CFStringRefs.
    let id_value = unsafe { CFDictionaryGetValue(info.as_ptr(), kSecCodeInfoIdentifier) };
    let identifier = read_cf_string(id_value)
        .ok_or_else(|| "code signature has no signing identifier".to_string())?;
    // SAFETY: `info` is valid and `kSecCodeInfoTeamIdentifier` is a system CFStringRef.
    let team_value = unsafe { CFDictionaryGetValue(info.as_ptr(), kSecCodeInfoTeamIdentifier) };
    let team_id = read_cf_string(team_value).filter(|team| !team.is_empty());
    Ok((identifier, team_id))
}

fn csops_blob_string(pid: libc::pid_t, op: u32) -> Option<String> {
    let mut buffer = [0_u8; 512];
    // SAFETY: `buffer` is writable for `buffer.len()` bytes.
    let rc = unsafe { csops(pid, op, buffer.as_mut_ptr().cast::<c_void>(), buffer.len()) };
    if rc != 0 {
        return None;
    }
    // `csops` string blobs start with a big-endian 8-byte header (magic, length).
    let total_len = usize::try_from(u32::from_be_bytes([
        buffer[4], buffer[5], buffer[6], buffer[7],
    ]))
    .ok()?;
    if total_len < 8 || total_len > buffer.len() {
        return None;
    }
    let payload = &buffer[8..total_len];
    let text = match CStr::from_bytes_until_nul(payload) {
        Ok(cstr) => cstr.to_string_lossy().into_owned(),
        Err(_) => String::from_utf8_lossy(payload).into_owned(),
    };
    if text.is_empty() { None } else { Some(text) }
}

fn verify_unlinked_peer_via_csops(pid: u32, expected_team_id: Option<&str>) -> Result<(), String> {
    let raw_pid = libc::pid_t::try_from(pid)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| format!("invalid peer pid {pid}"))?;
    let mut status_flags: u32 = 0;
    // SAFETY: `status_flags` is a valid writable `u32`.
    let rc = unsafe {
        csops(
            raw_pid,
            CS_OPS_STATUS,
            (&raw mut status_flags).cast::<c_void>(),
            std::mem::size_of::<u32>(),
        )
    };
    if rc != 0 || (status_flags & CS_VALID) == 0 {
        return Err(format!(
            "unlinked peer pid {pid} does not have a valid kernel code signature (rc={rc}, flags=0x{status_flags:x})"
        ));
    }
    let ident = csops_blob_string(raw_pid, CS_OPS_IDENTITY)
        .ok_or_else(|| format!("unlinked peer pid {pid} has no kernel signing identity"))?;
    if ident == DARWIN_LOCAL_SERVICE_BUNDLE_ID || ident == LEGACY_LOCAL_SERVICE_BUNDLE_ID {
        return Ok(());
    }
    if ident == DARWIN_SERVICE_BUNDLE_ID {
        if (status_flags & CS_ADHOC) != 0 {
            return Err(format!(
                "unlinked peer pid {pid} is ad-hoc signed while claiming {DARWIN_SERVICE_BUNDLE_ID}"
            ));
        }
        let peer_team = csops_blob_string(raw_pid, CS_OPS_TEAMID);
        if expected_team_id.is_some() && peer_team.as_deref() == expected_team_id {
            return Ok(());
        }
        return Err(format!(
            "unlinked peer pid {pid} team identifier {peer_team:?} does not match installed team {expected_team_id:?}"
        ));
    }
    Err(format!(
        "unlinked peer pid {pid} signing identity {ident:?} is not Sky CUA Service"
    ))
}

fn open_static_bundle(
    app_bundle: &Path,
) -> Result<(CfOwned, String, Option<String>, CfOwned), String> {
    let path_bytes = app_bundle.as_os_str().as_bytes();
    if path_bytes.is_empty() {
        return Err("empty app bundle path".to_string());
    }
    // SAFETY: `path_bytes` points to valid bytes for `path_bytes.len()`.
    let url = unsafe {
        CFURLCreateFromFileSystemRepresentation(
            ptr::null(),
            path_bytes.as_ptr(),
            path_bytes.len() as CFIndex,
            1,
        )
    };
    let url = CfOwned::from_retained(url).ok_or_else(|| "failed to build CFURL".to_string())?;

    let mut static_code: SecStaticCodeRef = ptr::null();
    // SAFETY: `url` is a valid CFURLRef and `static_code` is a valid out-pointer.
    let status = unsafe {
        SecStaticCodeCreateWithPath(url.as_ptr(), K_SEC_CS_DEFAULT_FLAGS, &raw mut static_code)
    };
    if status != ERR_SEC_SUCCESS {
        return Err(format!("SecStaticCodeCreateWithPath failed ({status})"));
    }
    let static_code = CfOwned::from_retained(static_code)
        .ok_or_else(|| "SecStaticCodeCreateWithPath returned null".to_string())?;

    let (identifier, team_id) = copy_signing_info(static_code.as_ptr())?;
    let expected_req = match identifier.as_str() {
        DARWIN_SERVICE_BUNDLE_ID => compile_requirement(PERSISTENT_SERVICE_REQUIREMENT)?,
        DARWIN_LOCAL_SERVICE_BUNDLE_ID => compile_requirement(LOCAL_SERVICE_REQUIREMENT)?,
        other => {
            return Err(format!(
                "unexpected Sky CUA Service bundle identifier: {other}"
            ));
        }
    };

    // SAFETY: `static_code` and `expected_req` are valid retained Security refs.
    let valid = unsafe {
        SecStaticCodeCheckValidity(
            static_code.as_ptr(),
            K_SEC_CS_STRICT_VALIDATE | K_SEC_CS_NO_NETWORK_ACCESS,
            expected_req.as_ptr(),
        )
    };
    if valid != ERR_SEC_SUCCESS {
        return Err(format!(
            "installed Sky CUA Service signature validation failed ({valid})"
        ));
    }

    let mut designated: SecRequirementRef = ptr::null();
    // SAFETY: `static_code` is valid and `designated` is a valid out-pointer.
    let dr_status = unsafe {
        SecCodeCopyDesignatedRequirement(
            static_code.as_ptr(),
            K_SEC_CS_DEFAULT_FLAGS,
            &raw mut designated,
        )
    };
    if dr_status != ERR_SEC_SUCCESS {
        return Err(format!(
            "SecCodeCopyDesignatedRequirement failed ({dr_status})"
        ));
    }
    let designated = CfOwned::from_retained(designated)
        .ok_or_else(|| "SecCodeCopyDesignatedRequirement returned null".to_string())?;

    if identifier == DARWIN_SERVICE_BUNDLE_ID {
        let mut dr_text: CFStringRef = ptr::null();
        // SAFETY: `designated` is a valid SecRequirementRef and `dr_text` is a valid out-pointer.
        let text_status = unsafe {
            SecRequirementCopyString(
                designated.as_ptr(),
                K_SEC_CS_DEFAULT_FLAGS,
                &raw mut dr_text,
            )
        };
        if text_status != ERR_SEC_SUCCESS {
            return Err(format!("SecRequirementCopyString failed ({text_status})"));
        }
        let dr_text = CfOwned::from_retained(dr_text)
            .ok_or_else(|| "SecRequirementCopyString returned null".to_string())?;
        let rendered = read_cf_string(dr_text.as_ptr())
            .ok_or_else(|| "unreadable designated requirement".to_string())?;
        if rendered.to_ascii_lowercase().contains("cdhash") {
            return Err(
                "signed Sky CUA Service bundle must not use a cdhash designated requirement"
                    .to_string(),
            );
        }
    }

    Ok((static_code, identifier, team_id, designated))
}

fn open_guest_code(pid: u32) -> Result<CfOwned, String> {
    let raw_pid = i32::try_from(pid)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| format!("invalid peer pid {pid}"))?;
    // SAFETY: `raw_pid` is a valid i32 pointer for `kCFNumberSInt32Type`.
    let pid_number = unsafe {
        CFNumberCreate(
            ptr::null(),
            K_CF_NUMBER_SINT32_TYPE,
            (&raw const raw_pid).cast(),
        )
    };
    let pid_number =
        CfOwned::from_retained(pid_number).ok_or_else(|| "CFNumberCreate failed".to_string())?;

    // SAFETY: `kSecGuestAttributePid` is a valid system CFStringRef and `pid_number` is retained.
    let key = unsafe { kSecGuestAttributePid };
    let keys = [key as CFTypeRef];
    let values = [pid_number.as_ptr()];
    // SAFETY: `keys` and `values` each contain 1 valid CFTypeRef with standard type callbacks.
    let attrs = unsafe {
        CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        )
    };
    let attrs =
        CfOwned::from_retained(attrs).ok_or_else(|| "CFDictionaryCreate failed".to_string())?;

    let mut guest: SecCodeRef = ptr::null();
    // SAFETY: `attrs` is a valid CFDictionaryRef and `guest` is a valid out-pointer.
    let status = unsafe {
        SecCodeCopyGuestWithAttributes(
            ptr::null(),
            attrs.as_ptr(),
            K_SEC_CS_DEFAULT_FLAGS,
            &raw mut guest,
        )
    };
    if status != ERR_SEC_SUCCESS {
        return Err(format!(
            "SecCodeCopyGuestWithAttributes({pid}) failed ({status})"
        ));
    }
    CfOwned::from_retained(guest)
        .ok_or_else(|| format!("SecCodeCopyGuestWithAttributes({pid}) returned null"))
}

/// If `service_executable` points to `.../Sky CUA Service.app/Contents/MacOS/sky-cua-service`,
/// return the enclosing `Sky CUA Service.app` bundle root.
#[must_use]
pub fn installed_bundle_root(service_executable: &Path) -> Option<PathBuf> {
    if !service_executable.ends_with(MACOS_SERVICE) {
        return None;
    }
    service_executable.ancestors().nth(3).map(Path::to_path_buf)
}

/// Strictly verify the static code signature of an installed `Sky CUA Service.app`.
///
/// Returns the verified bundle identifier (`DARWIN_SERVICE_BUNDLE_ID` or
/// `DARWIN_LOCAL_SERVICE_BUNDLE_ID`).
pub fn verify_installed_bundle_signature(app_bundle: &Path) -> Result<String, String> {
    let (_static_code, identifier, _team_id, _designated) = open_static_bundle(app_bundle)?;
    Ok(identifier)
}

/// Verify that the live process `pid` has a valid dynamic code signature matching
/// the installed `app_bundle`'s designated requirement and bundle identifier.
pub fn verify_peer_code_signature(pid: u32, app_bundle: &Path) -> Result<(), String> {
    let (_static_code, expected_id, _team_id, designated) = open_static_bundle(app_bundle)?;
    let guest = open_guest_code(pid)?;
    // SAFETY: `guest` and `designated` are valid retained Security refs.
    let status = unsafe {
        SecCodeCheckValidity(
            guest.as_ptr(),
            K_SEC_CS_NO_NETWORK_ACCESS,
            designated.as_ptr(),
        )
    };
    if status != ERR_SEC_SUCCESS {
        return Err(format!(
            "socket peer pid {pid} does not satisfy installed Sky CUA Service designated requirement ({status})"
        ));
    }
    let (peer_id, _peer_team) = copy_signing_info(guest.as_ptr())?;
    if peer_id != expected_id {
        return Err(format!(
            "socket peer pid {pid} signing identifier {peer_id:?} does not match {expected_id:?}"
        ));
    }
    Ok(())
}

/// Verify a stale peer during startup replacement after an in-place upgrade.
///
/// The newly installed `app_bundle` on disk must still pass strict verification.
/// When the old executable is still reachable, verifies the live guest against
/// the installed bundle's designated requirement or a local build identifier via
/// `SecCodeCheckValidity`. When an in-place upgrade has unlinked or replaced the
/// old bundle on disk (so `SecCodeCopyGuestWithAttributes` fails or
/// `SecCodeCheckValidity` returns `errSecCSStaticCodeChanged`), verifies the
/// live process's kernel-held code signature (`CS_VALID`, signing identity, and
/// matching Team ID) directly via `csops(2)`.
pub fn verify_stale_upgrade_peer_signature(pid: u32, app_bundle: &Path) -> Result<(), String> {
    let (_static_code, _expected_id, expected_team_id, designated) =
        open_static_bundle(app_bundle)?;
    let Ok(guest) = open_guest_code(pid) else {
        return verify_unlinked_peer_via_csops(pid, expected_team_id.as_deref());
    };
    let local_req = compile_requirement(LOCAL_SERVICE_REQUIREMENT)?;
    let legacy_local_req = compile_requirement(LEGACY_LOCAL_SERVICE_REQUIREMENT)?;
    let mut statuses = [0_i32; 3];
    for (slot, requirement) in statuses.iter_mut().zip([
        designated.as_ptr(),
        local_req.as_ptr(),
        legacy_local_req.as_ptr(),
    ]) {
        // SAFETY: `guest` and `requirement` are valid retained Security refs.
        let status = unsafe {
            SecCodeCheckValidity(guest.as_ptr(), K_SEC_CS_NO_NETWORK_ACCESS, requirement)
        };
        if status == ERR_SEC_SUCCESS {
            return Ok(());
        }
        if status == ERR_SEC_CS_STATIC_CODE_CHANGED {
            return verify_unlinked_peer_via_csops(pid, expected_team_id.as_deref());
        }
        *slot = status;
    }
    Err(format!(
        "stale socket peer pid {pid} does not match installed Sky CUA Service or local build ({}/{}/{})",
        statuses[0], statuses[1], statuses[2]
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::{Command, Stdio};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_bundle_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("sky-cua-{prefix}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn write_signed_test_bundle(root: &Path, bundle_id: &str, executable_source: &Path) -> PathBuf {
        let app = root.join("Sky CUA Service.app");
        let macos = app.join("Contents/MacOS");
        fs::create_dir_all(&macos).expect("create Contents/MacOS");
        let exe = macos.join("sky-cua-service");
        fs::copy(executable_source, &exe).expect("copy executable");
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{bundle_id}</string>
<key>CFBundleExecutable</key><string>sky-cua-service</string>
<key>CFBundleName</key><string>Sky CUA Service</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>1</string>
</dict></plist>
"#
        );
        fs::write(app.join("Contents/Info.plist"), plist).expect("write Info.plist");
        let status = Command::new("/usr/bin/codesign")
            .args([
                "--force",
                "--sign",
                "-",
                "--options",
                "runtime",
                "--timestamp=none",
            ])
            .arg(&app)
            .status()
            .expect("run codesign");
        assert!(status.success(), "codesign failed");
        app
    }

    #[test]
    fn installed_bundle_root_extracts_app_bundle_only_for_macos_service() {
        let path = Path::new("/tmp/root/Sky CUA Service.app/Contents/MacOS/sky-cua-service");
        assert_eq!(
            installed_bundle_root(path),
            Some(PathBuf::from("/tmp/root/Sky CUA Service.app"))
        );
        assert_eq!(
            installed_bundle_root(Path::new("/tmp/root/sky-cua-service")),
            None
        );
    }

    #[test]
    fn adhoc_local_bundle_verifies_static_and_live_peer_and_rejects_foreign_peer() {
        let dir = temp_bundle_dir("codesign-local");
        let app = write_signed_test_bundle(
            &dir,
            DARWIN_LOCAL_SERVICE_BUNDLE_ID,
            Path::new("/bin/sleep"),
        );
        assert_eq!(
            verify_installed_bundle_signature(&app).expect("valid local bundle"),
            DARWIN_LOCAL_SERVICE_BUNDLE_ID
        );

        let mut peer = Command::new(app.join("Contents/MacOS/sky-cua-service"))
            .arg("10")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn signed sleep");
        let verify_own = verify_peer_code_signature(peer.id(), &app);
        let _ = peer.kill();
        let _ = peer.wait();
        verify_own.expect("live peer from local bundle must verify");

        // A different process (this test binary) must not satisfy the app's designated requirement.
        let err = verify_peer_code_signature(std::process::id(), &app)
            .expect_err("unrelated process must be rejected");
        assert!(
            err.contains("designated requirement") || err.contains("signing identifier"),
            "unexpected error: {err}"
        );

        // Tampering with Info.plist invalidates the bundle.
        fs::write(app.join("Contents/Info.plist"), "tampered").expect("tamper plist");
        assert!(verify_installed_bundle_signature(&app).is_err());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn adhoc_signature_claiming_persistent_bundle_id_is_rejected() {
        let dir = temp_bundle_dir("codesign-spoof");
        let app = write_signed_test_bundle(&dir, DARWIN_SERVICE_BUNDLE_ID, Path::new("/bin/sleep"));
        let err = verify_installed_bundle_signature(&app)
            .expect_err("ad-hoc bundle claiming persistent bundle ID must be rejected");
        assert!(
            err.contains("validation failed") || err.contains("cdhash"),
            "unexpected error: {err}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn stale_upgrade_peer_verifies_in_kernel_even_after_old_bundle_is_unlinked() {
        let dir = temp_bundle_dir("codesign-unlinked");
        let old_root = dir.join("old");
        let new_root = dir.join("new");
        let old_app = write_signed_test_bundle(
            &old_root,
            DARWIN_LOCAL_SERVICE_BUNDLE_ID,
            Path::new("/bin/sleep"),
        );
        let new_app = write_signed_test_bundle(
            &new_root,
            DARWIN_LOCAL_SERVICE_BUNDLE_ID,
            Path::new("/bin/sleep"),
        );

        let mut peer = Command::new(old_app.join("Contents/MacOS/sky-cua-service"))
            .arg("10")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn old service");
        // Simulate `_install_darwin` removing the previous bundle while the old daemon runs.
        fs::remove_dir_all(&old_root).expect("unlink old bundle");

        let stale_ok = verify_stale_upgrade_peer_signature(peer.id(), &new_app);
        let _ = peer.kill();
        let _ = peer.wait();
        stale_ok.expect("unlinked stale local peer must verify in-kernel");

        // An unrelated running process must still be rejected as a stale upgrade peer.
        assert!(verify_stale_upgrade_peer_signature(std::process::id(), &new_app).is_err());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn stale_upgrade_peer_verifies_when_bundle_is_replaced_at_same_path() {
        let dir = temp_bundle_dir("codesign-same-path");
        let app = write_signed_test_bundle(
            &dir,
            DARWIN_LOCAL_SERVICE_BUNDLE_ID,
            Path::new("/bin/sleep"),
        );

        let mut peer = Command::new(app.join("Contents/MacOS/sky-cua-service"))
            .arg("10")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn old service");
        // Replace the bundle in-place at the exact same path with a distinct binary.
        fs::remove_dir_all(&app).expect("remove old app");
        let replaced = write_signed_test_bundle(
            &dir,
            DARWIN_LOCAL_SERVICE_BUNDLE_ID,
            Path::new("/usr/bin/true"),
        );
        assert_eq!(replaced, app);

        let stale_ok = verify_stale_upgrade_peer_signature(peer.id(), &replaced);
        let _ = peer.kill();
        let _ = peer.wait();
        stale_ok.expect("in-place replaced stale local peer must verify via csops fallback");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn unexpected_bundle_identifier_is_rejected() {
        assert_eq!(DARWIN_SERVICE_BUNDLE_ID, "com.heliasar.sky-cua.service");
        assert_eq!(
            DARWIN_LOCAL_SERVICE_BUNDLE_ID,
            "com.heliasar.sky-cua.service.local"
        );
        for invalid in [
            "com.example.other",
            "com.github.becksclair.sky-cua.service",
            LEGACY_LOCAL_SERVICE_BUNDLE_ID,
        ] {
            let dir = temp_bundle_dir("codesign-other-id");
            let app = write_signed_test_bundle(&dir, invalid, Path::new("/bin/sleep"));
            let err = verify_installed_bundle_signature(&app)
                .expect_err("foreign or legacy bundle identifier must be rejected");
            assert!(
                err.contains("unexpected Sky CUA Service bundle identifier"),
                "for {invalid}: got {err}"
            );
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn legacy_local_peer_is_rejected_steady_state_but_replaceable_during_upgrade() {
        let dir = temp_bundle_dir("codesign-legacy-upgrade");
        let old_root = dir.join("old");
        let new_root = dir.join("new");
        let old_app = write_signed_test_bundle(
            &old_root,
            LEGACY_LOCAL_SERVICE_BUNDLE_ID,
            Path::new("/bin/sleep"),
        );
        let new_app = write_signed_test_bundle(
            &new_root,
            DARWIN_LOCAL_SERVICE_BUNDLE_ID,
            Path::new("/bin/sleep"),
        );

        let mut peer = Command::new(old_app.join("Contents/MacOS/sky-cua-service"))
            .arg("10")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn legacy local service");

        // Steady-state calls must never accept a legacy-ID peer.
        assert!(verify_peer_code_signature(peer.id(), &new_app).is_err());

        // Startup replacement accepts the pre-0.12.21 local peer both before and after unlink.
        let before_unlink = verify_stale_upgrade_peer_signature(peer.id(), &new_app);
        fs::remove_dir_all(&old_root).expect("unlink legacy bundle");
        let after_unlink = verify_stale_upgrade_peer_signature(peer.id(), &new_app);
        let _ = peer.kill();
        let _ = peer.wait();
        before_unlink.expect("legacy local peer should be replaceable before unlink");
        after_unlink.expect("legacy local peer should be replaceable after unlink");

        let _ = fs::remove_dir_all(dir);
    }
}

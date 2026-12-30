//! Build a protected descriptor for the effective token and check opened objects.
//!
//! GetSecurityInfo returns one allocation containing the owner and DACL.
//! Never retain a pointer into that allocation past its LocalFree.

use std::{
    ffi::c_void,
    io,
    mem::{offset_of, size_of_val},
    os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
    ptr::null_mut,
};

use windows_sys::Win32::{
    Foundation::{ERROR_NO_TOKEN, ERROR_SUCCESS, GENERIC_ALL, GENERIC_WRITE, LocalFree},
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SE_OBJECT_TYPE,
        },
        DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorControl, GetTokenInformation,
        INHERIT_ONLY_ACE, IsValidAcl, IsValidSecurityDescriptor, IsValidSid,
        OWNER_SECURITY_INFORMATION, PSID, SE_DACL_PRESENT, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
        TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        DELETE, FILE_ALL_ACCESS, FILE_DELETE_CHILD, FILE_WRITE_ATTRIBUTES, FILE_WRITE_EA,
        WRITE_DAC, WRITE_OWNER,
    },
    System::{
        SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
        Threading::{GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken},
    },
};

use super::denied;

// OWNER RIGHTS is an ACE trustee referring to the object's current owner.
// It is never evidence of actual ownership or a private descriptor.
const OWNER_RIGHTS: &str = "S-1-3-4";

struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: Only successful Win32 calls returning LocalAlloc storage construct Local.
        unsafe {
            LocalFree(self.0);
        }
    }
}

impl Local {
    fn from_sddl(sddl: &str) -> io::Result<Self> {
        let wide: Vec<_> = sddl.encode_utf16().chain([0]).collect();
        let mut descriptor = null_mut();
        // SAFETY: A terminated SDDL string and writable output live through the call.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(descriptor))
    }
}

// SAFETY: The caller must supply a pointer to a live SID from Windows.
unsafe fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: The caller provides SID storage. Success allocates a terminated UTF-16 string.
    unsafe {
        if sid.is_null() || IsValidSid(sid) == 0 || ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(denied());
        }
        let _text = Local(text.cast());
        let mut length = 0;
        while *text.add(length) != 0 {
            length += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(text, length)).map_err(|_| denied())
    }
}

fn token_user(token: BorrowedHandle<'_>) -> io::Result<String> {
    // Aligned space for TOKEN_USER and the variable-length SID returned with it.
    let mut buffer = [0usize; 32];
    let mut length = 0;
    // SAFETY: Windows populates both TOKEN_USER and its SID in buffer before either is read.
    unsafe {
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut length,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        sid_text((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

fn effective_token() -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: Current-thread/process pseudo-handles need no cleanup. Exactly one
    // successful call transfers an owned query token to the caller.
    unsafe {
        if OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_NO_TOKEN as i32) {
                return Err(error);
            }
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(OwnedHandle::from_raw_handle(token))
    }
}

/// Current effective user with a protected, explicit, single-user descriptor.
pub(crate) struct User {
    sid: String,
    descriptor: Local,
}

impl User {
    /// Query the impersonation token when present, otherwise the process token.
    pub(crate) fn current() -> io::Result<Self> {
        let sid = token_user(effective_token()?.as_handle())?;
        let descriptor = Local::from_sddl(&format!("O:{sid}D:P(A;;FA;;;{sid})"))?;
        Ok(Self { sid, descriptor })
    }

    /// Borrow the descriptor for synchronous object creation. Keep this User alive.
    pub(crate) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor.0,
            bInheritHandle: 0,
        }
    }

    /// Require a token identifying this user, with TOKEN_QUERY access.
    pub(crate) fn verify_token(&self, token: BorrowedHandle<'_>) -> io::Result<()> {
        if token_user(token)? != self.sid {
            return Err(denied());
        }
        Ok(())
    }

    /// Require the exact owner and private DACL on an opened file or pipe.
    pub(crate) fn verify(
        &self,
        handle: BorrowedHandle<'_>,
        kind: SE_OBJECT_TYPE,
    ) -> io::Result<()> {
        self.check(handle, kind, true)
    }

    /// Refuse ancestors that let outsiders remove or redirect the next component.
    pub(super) fn ancestor(&self, handle: BorrowedHandle<'_>) -> io::Result<()> {
        self.check(handle, SE_FILE_OBJECT, false)
    }

    fn trusted(&self, sid: &str) -> bool {
        // LocalSystem, built-in administrators and the Windows Modules Installer
        // can own system ancestors. None qualifies for the private leaf.
        sid == self.sid
            || matches!(
                sid,
                "S-1-5-18"
                    | "S-1-5-32-544"
                    | "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
            )
    }

    fn check(
        &self,
        handle: BorrowedHandle<'_>,
        kind: SE_OBJECT_TYPE,
        private: bool,
    ) -> io::Result<()> {
        let mut owner = null_mut();
        let mut acl = null_mut();
        let mut descriptor = null_mut();
        let mut control = 0;
        let mut revision = 0;
        // SAFETY: The live handle identifies the object. The returned owner and
        // DACL are inspected only with the containing descriptor alive.
        unsafe {
            let status = GetSecurityInfo(
                handle.as_raw_handle(),
                kind,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut acl,
                null_mut(),
                &mut descriptor,
            );
            if status != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            let _descriptor = Local(descriptor);
            if descriptor.is_null()
                || IsValidSecurityDescriptor(descriptor) == 0
                || GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) == 0
                || control & SE_DACL_PRESENT == 0
                || acl.is_null()
                || IsValidAcl(acl) == 0
                || (*acl).AceCount == 0
            {
                return Err(denied());
            }
            let owner = sid_text(owner)?;
            if !self.trusted(&owner)
                || (private
                    && (owner != self.sid
                        || control & SE_DACL_PROTECTED == 0
                        || (*acl).AceCount != 1))
            {
                return Err(denied());
            }
            for index in 0..u32::from((*acl).AceCount) {
                let mut raw = null_mut();
                if GetAce(acl, index, &mut raw) == 0 {
                    return Err(denied());
                }
                self.check_ace(raw.cast(), private)?;
            }
        }
        Ok(())
    }

    // SAFETY: header must point to an ACE obtained from GetAce on a live validated ACL.
    // The enclosing descriptor's actual owner must already have passed check().
    unsafe fn check_ace(&self, header: *const ACE_HEADER, private: bool) -> io::Result<()> {
        // SAFETY: Read only the common header until the ACE type and size are checked.
        let header_value = unsafe { *header };
        let flags = u32::from(header_value.AceFlags);
        let kind = u32::from(header_value.AceType);
        if !private && (flags & INHERIT_ONLY_ACE != 0 || kind == ACCESS_DENIED_ACE_TYPE) {
            return Ok(());
        }
        let bytes = usize::from(header_value.AceSize);
        let start = offset_of!(ACCESS_ALLOWED_ACE, SidStart);
        if kind != ACCESS_ALLOWED_ACE_TYPE || bytes < start + 8 {
            return Err(denied());
        }
        // SAFETY: An ordinary allow ACE starts with a mask and then an eight-byte
        // SID header. Bound its subauthorities before passing the SID to Windows.
        let (mask, sid) = unsafe {
            let sid = header.cast::<u8>().add(start);
            if start + 8 + 4 * usize::from(*sid.add(1)) != bytes {
                return Err(denied());
            }
            (
                (*header.cast::<ACCESS_ALLOWED_ACE>()).Mask,
                sid_text(sid.cast_mut().cast())?,
            )
        };
        // A drive root can allow creating new children. Every child is opened
        // independently and its owner verified before use.
        const REDIRECT: u32 = DELETE
            | WRITE_DAC
            | WRITE_OWNER
            | FILE_DELETE_CHILD
            | FILE_WRITE_ATTRIBUTES
            | FILE_WRITE_EA
            | GENERIC_WRITE
            | GENERIC_ALL;
        // CPython v3.12.10 Modules/posixmodule.c:5031 grants OW full
        // access on mode-0700 temp directories. On an ancestor, check()
        // already verified who that trustee denotes on this exact handle.
        if (private && (flags != 0 || mask != FILE_ALL_ACCESS || sid != self.sid))
            || (!private && mask & REDIRECT != 0 && sid != OWNER_RIGHTS && !self.trusted(&sid))
        {
            return Err(denied());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_store::{ensure_directory, open_directory, read, replace};
    use std::{os::windows::ffi::OsStrExt, path::Path};
    use windows_sys::Win32::Security::{PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW};

    fn set_dacl(path: &Path, sddl: &str) {
        let descriptor = Local::from_sddl(sddl).unwrap();
        let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: Both buffers outlive the call on this disposable fixture.
        assert_ne!(
            unsafe {
                SetFileSecurityW(
                    name.as_ptr(),
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    descriptor.0,
                )
            },
            0
        );
    }

    fn expose(path: &Path, mask: &str) {
        let user = User::current().unwrap();
        set_dacl(path, &format!("D:P(A;;FA;;;{})(A;;{mask};;;WD)", user.sid));
    }

    #[test]
    fn python_temp_owner_rights_require_a_trusted_ancestor_owner() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("python-temp");
        let profile = parent.join("network");
        ensure_directory(&parent).unwrap();
        let dir = open_directory(&parent).unwrap();
        set_dacl(
            &parent,
            "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;OW)",
        );
        let mut user = User::current().unwrap();
        assert!(!user.trusted(OWNER_RIGHTS));
        user.ancestor(dir.as_handle()).unwrap();
        assert!(open_directory(&parent).is_err());
        ensure_directory(&profile).unwrap();
        replace(&profile, "key", b"first").unwrap();
        assert_eq!(read(&profile, "key", 8).unwrap(), b"first");

        // Model a different caller without assigning a foreign owner, which
        // would require elevated privileges. Only the owner check can fail.
        user.sid = "S-1-5-21-1-2-3-1234".into();
        assert!(user.ancestor(dir.as_handle()).is_err());

        // OW must not exempt any other trustee on the same ancestor.
        set_dacl(
            &parent,
            "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;OW)(A;;0x40;;;WD)",
        );
        assert!(open_directory(&profile).is_err());
    }

    #[test]
    fn owner_rights_never_substitute_for_a_private_file_or_directory_ace() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("network");
        ensure_directory(&profile).unwrap();
        replace(&profile, "key", b"first").unwrap();
        set_dacl(&profile.join("key"), "D:P(A;;FA;;;OW)");
        assert!(read(&profile, "key", 8).is_err());
        assert!(replace(&profile, "key", b"next").is_err());
        set_dacl(&profile, "D:P(A;;FA;;;OW)");
        assert!(open_directory(&profile).is_err());
        assert!(ensure_directory(&profile).is_err());
    }

    #[test]
    fn inherited_and_shared_descriptors_are_never_upgraded_in_place() {
        let temp = tempfile::tempdir().unwrap();
        let private = temp.path().join("private");
        let inherited = temp.path().join("inherited");
        std::fs::create_dir(&inherited).unwrap();
        assert!(ensure_directory(&inherited).is_err());
        ensure_directory(&private).unwrap();
        replace(&private, "key", b"original").unwrap();
        expose(&private.join("key"), "FR");
        assert!(read(&private, "key", 8).is_err());
        assert!(replace(&private, "key", b"new").is_err());
        assert_eq!(std::fs::read(private.join("key")).unwrap(), b"original");
        expose(&private, "FR");
        assert!(open_directory(&private).is_err());
        assert!(ensure_directory(&private).is_err());
    }

    #[test]
    fn shared_delete_child_on_an_ancestor_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("private");
        let child = parent.join("nested");
        ensure_directory(&child).unwrap();
        expose(&parent, "0x40");
        assert!(open_directory(&child).is_err());
        assert!(ensure_directory(&parent.join("new")).is_err());
        assert!(!parent.join("new").exists());
    }

    #[test]
    fn owner_and_ace_must_match_the_effective_user() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("private");
        ensure_directory(&path).unwrap();
        let file = open_directory(&path).unwrap();
        let mut user = User::current().unwrap();
        user.verify_token(effective_token().unwrap().as_handle())
            .unwrap();
        user.sid = "S-1-5-32-544".into();
        assert!(
            user.verify_token(effective_token().unwrap().as_handle())
                .is_err()
        );
        assert!(user.verify(file.as_handle(), SE_FILE_OBJECT).is_err());
    }
}

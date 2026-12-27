// Checks who created a named pipe.
//
// Any user of the PC can create a pipe with any free name. While the dock isn't
// running, a program of another user could take the name of one of its pipes and
// receive what is meant for the dock. So a client checks the pipe's owner after
// it connects and before it sends anything.
//
// This file is also compiled into helpers in src/bin, which are not linked
// against the Tauri lib.

use std::io::{Error, ErrorKind, Result};
use std::os::windows::io::AsRawHandle;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    EqualSid, GetKernelObjectSecurity, GetSecurityDescriptorOwner, GetTokenInformation, IsWellKnownSid, TokenUser,
    WinBuiltinAdministratorsSid, WinLocalSystemSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Fails unless the connected `pipe` was created by this program's own user, by
/// an administrator or by the system. A dock that runs with administrator rights
/// creates pipes that belong to the administrators.
pub fn check(pipe: &impl AsRawHandle) -> Result<()> {
    // Both buffers are of u64, because the structures in them need alignment.
    let mut descriptor = [0u64; 64];
    let mut user = [0u64; 32];
    // SAFETY: every pointer refers to one of the two buffers, which outlive the
    // calls, with its real size. Each result is checked before it is used, and
    // the SIDs point into the buffers.
    unsafe {
        let mut needed = 0;
        let sd = PSECURITY_DESCRIPTOR(descriptor.as_mut_ptr().cast());
        let size = std::mem::size_of_val(&descriptor) as u32;
        GetKernelObjectSecurity(HANDLE(pipe.as_raw_handle()), OWNER_SECURITY_INFORMATION.0, Some(sd), size, &mut needed)?;
        let mut owner = PSID::default();
        GetSecurityDescriptorOwner(sd, &mut owner, &mut Default::default())?;

        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let size = std::mem::size_of_val(&user) as u32;
        let read = GetTokenInformation(token, TokenUser, Some(user.as_mut_ptr().cast()), size, &mut needed);
        let _ = CloseHandle(token);
        read?;
        let me = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;

        if !owner.is_invalid() && is_trusted(owner, me) {
            return Ok(());
        }
    }
    Err(Error::new(ErrorKind::PermissionDenied, "another user's program has taken the name of the dock's pipe"))
}

/// # Safety
/// Both must point to valid SIDs.
unsafe fn is_trusted(owner: PSID, me: PSID) -> bool {
    EqualSid(owner, me).is_ok()
        || IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool()
        || IsWellKnownSid(owner, WinLocalSystemSid).as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Security::{CreateWellKnownSid, WinLocalServiceSid, WELL_KNOWN_SID_TYPE};

    fn sid(kind: WELL_KNOWN_SID_TYPE) -> [u64; 16] {
        let mut buf = [0u64; 16];
        let mut size = std::mem::size_of_val(&buf) as u32;
        // SAFETY: the buffer is larger than any SID.
        unsafe { CreateWellKnownSid(kind, None, Some(PSID(buf.as_mut_ptr().cast())), &mut size) }.unwrap();
        buf
    }

    #[test]
    fn only_this_user_administrators_and_the_system_are_trusted() {
        let (mut service, mut admins, mut system) =
            (sid(WinLocalServiceSid), sid(WinBuiltinAdministratorsSid), sid(WinLocalSystemSid));
        let p = |b: &mut [u64; 16]| PSID(b.as_mut_ptr().cast());
        // SAFETY: all three buffers hold valid SIDs.
        unsafe {
            assert!(is_trusted(p(&mut service), p(&mut service)));
            assert!(is_trusted(p(&mut admins), p(&mut service)) && is_trusted(p(&mut system), p(&mut service)));
            assert!(!is_trusted(p(&mut service), p(&mut admins)));
        }
    }
}

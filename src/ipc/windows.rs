//! Local-only pipe with an explicit owner and a DACL granting just that user access.

#[cfg(any(feature = "bekko", test))]
use interprocess::{
    local_socket::{tokio::Listener, GenericFilePath, ListenerOptions, ToFsName},
    os::windows::{local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor},
};
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    ptr::null_mut,
    time::Duration,
};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use widestring::U16CStr;
use windows_sys::Win32::{
    Foundation::{LocalFree, ERROR_PIPE_BUSY},
    Security::{
        Authorization::{ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT},
        GetTokenInformation, TokenUser, OWNER_SECURITY_INFORMATION, PSID, TOKEN_QUERY,
    },
    System::{
        SystemServices::SE_TOKEN_USER,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

pub type Client = NamedPipeClient;
pub struct Endpoint {
    pipe: String,
    sid: String,
}

impl Endpoint {
    pub fn new(root: &Path) -> io::Result<Self> {
        let sid = current_user()?;
        let hash = den::source::hash(root.as_os_str().as_encoded_bytes());
        Ok(Self {
            pipe: format!(r"\\.\pipe\den-{sid}-{hash}"),
            sid,
        })
    }

    #[cfg(any(feature = "bekko", test))]
    pub fn listen(&self) -> io::Result<Listener> {
        use widestring::U16CString;
        // interprocess rejects remote clients and sets FILE_FLAG_FIRST_PIPE_INSTANCE.
        let sddl = U16CString::from_str(format!("O:{0}D:P(A;;GA;;;{0})", self.sid)).unwrap();
        ListenerOptions::new()
            .name(self.pipe.as_str().to_fs_name::<GenericFilePath>()?)
            .security_descriptor(SecurityDescriptor::deserialize(&sddl)?)
            .create_tokio()
    }

    pub async fn connect(&self) -> io::Result<Option<Client>> {
        // Tokio requests SECURITY_IDENTIFICATION and lets us bound PIPE_BUSY
        // waits without leaving a blocking WaitNamedPipe task behind on exit.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            match ClientOptions::new().open(&self.pipe) {
                Ok(client) => {
                    if pipe_owner(&client)? != self.sid {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "daemon pipe belongs to another user",
                        ));
                    }
                    return Ok(Some(client));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e)
                    if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

fn current_user() -> io::Result<String> {
    let mut token = null_mut();
    let mut user = SE_TOKEN_USER::default();
    let mut size = 0;
    // SAFETY: the process pseudo-handle is valid, and on success the returned
    // token handle is owned. SE_TOKEN_USER includes aligned storage for the SID.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            (&raw mut user).cast(),
            size_of::<SE_TOKEN_USER>() as u32,
            &mut size,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        sid_string(user.Anonymous1.User.Sid)
    }
}

fn pipe_owner(client: &Client) -> io::Result<String> {
    let mut owner = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: the handle stays open and the owner SID remains valid until
    // LocalFree releases the security descriptor allocated by GetSecurityInfo.
    unsafe {
        let error = GetSecurityInfo(
            client.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        );
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        let result = sid_string(owner);
        LocalFree(descriptor);
        result
    }
}

// SAFETY: sid must point to a valid SID for the duration of the conversion.
unsafe fn sid_string(sid: PSID) -> io::Result<String> {
    let mut ptr = null_mut();
    unsafe {
        if ConvertSidToStringSidW(sid, &mut ptr) == 0 {
            return Err(io::Error::last_os_error());
        }
        let sid = U16CStr::from_ptr_str(ptr).to_string_lossy();
        LocalFree(ptr.cast());
        Ok(sid)
    }
}

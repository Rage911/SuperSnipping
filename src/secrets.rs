//! Ключи API в диспетчере учётных данных Windows.

use crate::config::Service;
use crate::util::{pw, w};
use windows::Win32::Security::Credentials::*;
use windows::core::{PWSTR, Result};

fn target(s: Service) -> Vec<u16> {
    w(match s {
        Service::Local => "SuperSnipping/local",
        Service::MyMemory => "SuperSnipping/mymemory",
        Service::Claude => "SuperSnipping/claude",
        Service::OpenRouter => "SuperSnipping/openrouter",
        Service::LmStudio => "SuperSnipping/lmstudio",
        Service::OpenAi => "SuperSnipping/openai",
    })
}

pub fn load(s: Service) -> String {
    if !s.is_ai() {
        return String::new();
    }
    let name = target(s);
    unsafe {
        let mut p = std::ptr::null_mut();
        if CredReadW(pw(&name), CRED_TYPE_GENERIC, None, &mut p).is_err() || p.is_null() {
            return String::new();
        }
        let c = &*p;
        let key = if c.CredentialBlob.is_null() {
            String::new()
        } else {
            let b = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
            String::from_utf8_lossy(b).into_owned()
        };
        CredFree(p as *const _);
        key
    }
}

/// Пустой ключ удаляет запись.
pub fn save(s: Service, key: &str) -> Result<()> {
    let mut name = target(s);
    unsafe {
        if key.is_empty() {
            if !load(s).is_empty() {
                CredDeleteW(pw(&name), CRED_TYPE_GENERIC, None)?;
            }
            return Ok(());
        }
        let mut user = w("api-key");
        let c = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(name.as_mut_ptr()),
            CredentialBlobSize: key.len() as u32,
            CredentialBlob: key.as_ptr() as *mut u8,
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        CredWriteW(&c, 0)
    }
}

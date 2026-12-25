//! HTTPS через встроенный в Windows WinHTTP: без лишних библиотек и с системным прокси.

use crate::util::{pw, w};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::Networking::WinHttp::*;
use windows::core::{Error, PCWSTR};

#[derive(Debug, PartialEq)]
pub struct Url {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl Url {
    pub fn parse(s: &str) -> Option<Url> {
        let (scheme, rest) = s.trim().split_once("://")?;
        let secure = match scheme.to_ascii_lowercase().as_str() {
            "https" => true,
            "http" => false,
            _ => return None,
        };
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let (h, tail) = v6.split_once(']')?;
            (format!("[{h}]"), tail.strip_prefix(':'))
        } else if let Some((h, p)) = authority.split_once(':') {
            (h.to_string(), Some(p))
        } else {
            (authority.to_string(), None)
        };
        let port = match port {
            Some(p) => p.parse().ok()?,
            None if secure => 443,
            None => 80,
        };
        let bad = |c: char| c.is_whitespace() || c.is_control() || "@?#\\".contains(c);
        if host.is_empty() || host.contains(bad) || path.contains(bad) {
            return None;
        }
        Some(Url {
            secure,
            host,
            port,
            path: path.to_string(),
        })
    }

    /// Адрес этого компьютера или домашней сети: туда можно ходить и без шифрования.
    pub fn is_local(&self) -> bool {
        let h = self.host.trim_matches(['[', ']']).to_ascii_lowercase();
        if h == "localhost" || h.ends_with(".localhost") {
            return true;
        }
        match h.parse::<std::net::IpAddr>() {
            Ok(std::net::IpAddr::V4(a)) => a.is_loopback() || a.is_private() || a.is_link_local(),
            Ok(std::net::IpAddr::V6(a)) => a.is_loopback() || (a.segments()[0] & 0xfe00) == 0xfc00,
            Err(_) => false,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum NetError {
    Timeout,
    Tls,
    Offline(String),
    Cancelled,
}

struct Handle(*mut c_void);

impl Handle {
    fn new(p: *mut c_void) -> Result<Handle, NetError> {
        if p.is_null() {
            Err(net_error(Error::from_thread()))
        } else {
            Ok(Handle(p))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn net_error(e: Error) -> NetError {
    // Коды WinHTTP приходят завёрнутыми в HRESULT.
    let is = |c: u32| e.code().0 as u32 == 0x8007_0000 | c;
    if is(ERROR_WINHTTP_TIMEOUT) {
        NetError::Timeout
    } else if is(ERROR_WINHTTP_SECURE_FAILURE) {
        NetError::Tls
    } else {
        // Тексты ошибок WinHTTP в общем справочнике Windows не лежат, поэтому даём код.
        NetError::Offline(format!("WinHTTP {}", e.code().0 as u32 & 0xffff))
    }
}

/// Выполняет запрос. Заголовок `status` приходит до тела, а тело отдаётся кусками
/// сразу по мере получения. Работает в фоновом потоке и блокирует его.
pub fn request(
    method: &str,
    url: &Url,
    headers: &[(String, String)],
    body: &[u8],
    cancel: &AtomicBool,
    mut on_chunk: impl FnMut(u32, &[u8]),
) -> Result<u32, NetError> {
    send(method, url, headers, body, cancel, false, &mut on_chunk)
}

/// Скачивает файл. Ключей в таком запросе нет, поэтому переадресация разрешена: GitHub отдаёт
/// файлы с другого своего адреса.
pub fn fetch(
    url: &Url,
    cancel: &AtomicBool,
    on_chunk: &mut dyn FnMut(u32, &[u8]),
) -> Result<u32, NetError> {
    send("GET", url, &[], &[], cancel, true, on_chunk)
}

fn send(
    method: &str,
    url: &Url,
    headers: &[(String, String)],
    body: &[u8],
    cancel: &AtomicBool,
    follow: bool,
    on_chunk: &mut dyn FnMut(u32, &[u8]),
) -> Result<u32, NetError> {
    let stop = || {
        if cancel.load(Relaxed) {
            Err(NetError::Cancelled)
        } else {
            Ok(())
        }
    };
    let (agent, host, path, verb) = (w("SuperSnipping"), w(&url.host), w(&url.path), w(method));
    let mut head = String::new();
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    let head: Vec<u16> = head.encode_utf16().collect();
    unsafe {
        let session = Handle::new(WinHttpOpen(
            pw(&agent),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        // Приём ждём дольше: модель может подумать, прежде чем начать отвечать. А файлы отдают сразу.
        let wait = if follow { 20_000 } else { 120_000 };
        WinHttpSetTimeouts(session.0, 10_000, 15_000, 60_000, wait).map_err(net_error)?;
        let conn = Handle::new(WinHttpConnect(session.0, pw(&host), url.port, 0))?;
        let flags = if url.secure {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let req = Handle::new(WinHttpOpenRequest(
            conn.0,
            pw(&verb),
            pw(&path),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        ))?;
        // Переадресация унесла бы ключ API на чужой сервер.
        if !follow {
            WinHttpSetOption(
                Some(req.0 as *const _),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_le_bytes()),
            )
            .map_err(net_error)?;
        }
        stop()?;
        WinHttpSendRequest(
            req.0,
            (!head.is_empty()).then_some(&head[..]),
            (!body.is_empty()).then_some(body.as_ptr() as *const _),
            body.len() as u32,
            body.len() as u32,
            0,
        )
        .map_err(net_error)?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(net_error)?;
        let mut status = 0u32;
        let mut n = 4u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut _ as *mut _),
            &mut n,
            std::ptr::null_mut(),
        )
        .map_err(net_error)?;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            stop()?;
            let mut ready = 0u32;
            WinHttpQueryDataAvailable(req.0, &mut ready).map_err(net_error)?;
            if ready == 0 {
                return Ok(status);
            }
            let mut got = 0u32;
            WinHttpReadData(
                req.0,
                buf.as_mut_ptr() as *mut _,
                ready.min(buf.len() as u32),
                &mut got,
            )
            .map_err(net_error)?;
            if got == 0 {
                return Ok(status);
            }
            on_chunk(status, &buf[..got as usize]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_addresses() {
        let u = Url::parse("https://api.example.com/v1/messages").unwrap();
        assert_eq!(
            (u.secure, u.host.as_str(), u.port),
            (true, "api.example.com", 443)
        );
        assert_eq!(u.path, "/v1/messages");
        let u = Url::parse("http://localhost:11434/v1").unwrap();
        assert_eq!((u.secure, u.port, u.is_local()), (false, 11434, true));
        assert!(Url::parse("http://[::1]:8080/x").unwrap().is_local());
        assert!(Url::parse("http://192.168.1.5/").unwrap().is_local());
        assert!(!Url::parse("http://8.8.8.8/").unwrap().is_local());
        assert!(!Url::parse("http://localhost.evil.com/").unwrap().is_local());
        for bad in [
            "",
            "api.example.com",
            "ftp://x/",
            "https:///x",
            "https://a b/",
            "https://u@h/",
            "http://h:99999/",
        ] {
            assert!(Url::parse(bad).is_none(), "{bad}");
        }
    }
}

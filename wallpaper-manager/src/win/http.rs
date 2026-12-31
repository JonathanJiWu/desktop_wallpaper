use std::ffi::c_void;
use std::io::{self, Read};
use std::ptr;
use std::sync::{Arc, OnceLock};

use windows::Win32::Networking::WinHttp::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::github::{Http, Request, Response};
use crate::{Error, Result};

/// HTTP through WinHTTP, which brings the system's certificates and proxy settings with it.
/// Costs nothing until the first request.
#[derive(Default)]
pub struct WinHttp {
    session: OnceLock<Arc<Handle>>,
}

/// A WinHTTP handle that is closed when no longer needed.
struct Handle(*mut c_void);

// SAFETY: WinHTTP handles may be used from any thread.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Handle {
    fn new(handle: *mut c_void) -> Result<Handle> {
        if handle.is_null() { Err(offline(windows::core::Error::from_thread())) } else { Ok(Handle(handle)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is valid and not used again.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

impl WinHttp {
    fn session(&self) -> Result<Arc<Handle>> {
        if self.session.get().is_none() {
            // If two threads get here at once, one of the sessions is dropped.
            let _ = self.session.set(Arc::new(open_session()?));
        }
        self.session.get().cloned().ok_or_else(|| Error::new("There is no session."))
    }
}

fn open_session() -> Result<Handle> {
    let agent = HSTRING::from(concat!("WallpaperManager/", env!("CARGO_PKG_VERSION")));
    // SAFETY: plain calls with valid arguments; the options are optional extras.
    unsafe {
        let session =
            Handle::new(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 30_000).map_err(offline)?;
        // Windows would send a key along to wherever a redirect leads.
        let never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
        WinHttpSetOption(Some(session.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&never)).map_err(offline)?;
        for (option, value) in [
            (WINHTTP_OPTION_DECOMPRESSION, WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE),
            (WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL, WINHTTP_PROTOCOL_FLAG_HTTP2),
        ] {
            let _ = WinHttpSetOption(Some(session.0), option, Some(&value.to_ne_bytes()));
        }
        Ok(session)
    }
}

/// How much is sent at a time. Each part has its own time limit, however large the whole thing is.
const PART: usize = 64 << 10;

impl Http for WinHttp {
    fn send(&self, request: &Request) -> Result<Response> {
        let Request { method, address, headers, body } = *request;
        let (secure, host, port, path) = split(address).ok_or_else(|| Error::new(format!("Bad address: {address}")))?;
        let headers: String = headers.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
        let headers: Vec<u16> = headers.encode_utf16().collect();
        let accept = [w!("*/*"), PCWSTR::null()];
        // SAFETY: every pointer outlives the call it is passed to, and the handles stay open for
        // as long as they are used.
        unsafe {
            let session = self.session()?;
            let connection = Handle::new(WinHttpConnect(session.0, &HSTRING::from(host), port, 0))?;
            let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
            let (method, path, none) = (HSTRING::from(method), HSTRING::from(path), PCWSTR::null());
            let request =
                Handle::new(WinHttpOpenRequest(connection.0, &method, &path, none, none, accept.as_ptr(), flags))?;
            let headers = (!headers.is_empty()).then_some(headers.as_slice());
            WinHttpSendRequest(request.0, headers, None, 0, body.len() as u32, 0).map_err(offline)?;
            for part in body.chunks(PART) {
                let mut sent = 0;
                while sent < part.len() {
                    let (rest, mut count) = (&part[sent..], 0);
                    WinHttpWriteData(request.0, Some(rest.as_ptr().cast()), rest.len() as u32, &mut count)
                        .map_err(offline)?;
                    sent += count as usize;
                }
            }
            WinHttpReceiveResponse(request.0, ptr::null_mut()).map_err(offline)?;

            let mut lines = raw_headers(&request).into_iter();
            // The first line is "HTTP/1.1 200 OK".
            let status = lines.next().and_then(|line| line.split(' ').nth(1)?.parse().ok()).unwrap_or(0);
            let headers =
                lines.filter_map(|line| line.split_once(':').map(|(k, v)| (k.into(), v.trim().into()))).collect();
            Ok(Response {
                status,
                headers,
                body: Box::new(Body { request, _connection: connection, _session: session }),
            })
        }
    }
}

/// Closed in this order. The session must last as long as anything that uses it.
struct Body {
    request: Handle,
    _connection: Handle,
    _session: Arc<Handle>,
}

impl Read for Body {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut read = 0;
        let size = buffer.len().try_into().unwrap_or(u32::MAX);
        // SAFETY: the buffer is at least `size` bytes long.
        unsafe { WinHttpReadData(self.request.0, buffer.as_mut_ptr().cast(), size, &mut read) }
            .map_err(|error| io::Error::other(reason(&error)))?;
        Ok(read as usize)
    }
}

/// The status line and the headers.
fn raw_headers(request: &Handle) -> Vec<String> {
    let mut size = 0;
    let mut query = |buffer: Option<*mut c_void>| {
        // SAFETY: `size` says how large the buffer is; without one, the call only reports the size.
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_RAW_HEADERS_CRLF,
                PCWSTR::null(),
                buffer,
                &mut size,
                ptr::null_mut(),
            )
        }
        .is_ok()
        .then_some(size as usize)
        .ok_or(size as usize)
    };
    let mut text = vec![0u16; query(None).unwrap_or_else(|size| size).div_ceil(2)];
    match query(Some(text.as_mut_ptr().cast())) {
        Ok(size) => String::from_utf16_lossy(&text[..size / 2]).lines().map(Into::into).collect(),
        Err(_) => Vec::new(),
    }
}

/// Takes `https://host:port/path` apart.
fn split(address: &str) -> Option<(bool, &str, u16, &str)> {
    let (scheme, rest) = address.split_once("://")?;
    let secure = match scheme {
        "https" => true,
        "http" => false,
        _ => return None,
    };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    match host.split_once(':') {
        Some((host, port)) => Some((secure, host, port.parse().ok()?, path)),
        None => Some((secure, host, if secure { 443 } else { 80 }, path)),
    }
}

fn offline(error: windows::core::Error) -> Error {
    Error::Offline(reason(&error))
}

/// Windows has no texts for the errors of WinHTTP.
fn reason(error: &windows::core::Error) -> String {
    // The low half of the code is the original error number.
    match error.code().0 as u32 & 0xFFFF {
        12002 => "it took too long to answer".into(),
        12007 => "its name couldn't be looked up".into(),
        12029 => "it was impossible to connect".into(),
        12030 | 12152 => "the connection broke".into(),
        12175 | 12037 | 12038 | 12045 | 12157 => "the secure connection failed".into(),
        code => format!("error {code}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};

    use super::*;

    fn get(http: &WinHttp, address: &str, headers: &[(&str, &str)]) -> Result<Response> {
        http.send(&Request { method: "GET", address, headers, body: &[] })
    }

    /// Answers one connection per reply and returns the requests it got.
    fn serve(replies: Vec<Vec<u8>>) -> (String, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let answer = |reply: Vec<u8>| {
                let (mut stream, _) = listener.accept().unwrap();
                let lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let request: Vec<_> = lines.map_while(|line| line.ok().filter(|line| !line.is_empty())).collect();
                stream.write_all(&reply).unwrap();
                request.join("\n")
            };
            replies.into_iter().map(answer).collect()
        });
        (address, handle)
    }

    fn reply(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n", body.len());
        [head.as_bytes(), body].concat()
    }

    #[test]
    fn fetches_status_headers_and_a_large_body() {
        let body: Vec<u8> = (0..300_000u32).map(|n| (n % 251) as u8).collect();
        let (address, server) = serve(vec![reply("200 OK", "X-RateLimit-Remaining: 42\r\n", &body)]);
        let http = WinHttp::default();
        let mut response =
            get(&http, &format!("{address}/a%20b.png?x=1&y=2"), &[("Authorization", "Bearer secret")]).unwrap();
        assert_eq!(response.status, 200);
        assert!(response.headers.contains(&("X-RateLimit-Remaining".into(), "42".into())), "{:?}", response.headers);
        let mut received = Vec::new();
        response.body.read_to_end(&mut received).unwrap();
        assert!(received == body, "{} bytes", received.len());

        let request = &server.join().unwrap()[0];
        assert!(request.starts_with("GET /a%20b.png?x=1&y=2 HTTP/1.1"), "{request}");
        assert!(
            request.contains("Authorization: Bearer secret") && request.contains("User-Agent: WallpaperManager/"),
            "{request}"
        );
    }

    #[test]
    fn data_can_be_sent_however_much_it_is() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/new", listener.local_addr().unwrap());
        let data: Vec<u8> = (0..3_000_000u32).map(|n| (n % 253) as u8).collect();
        let size = data.len();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                reader.read_line(&mut head).unwrap();
            }
            let mut received = vec![0; size];
            reader.read_exact(&mut received).unwrap();
            stream.write_all(&reply("201 Created", "", b"{}")).unwrap();
            (head, received)
        });
        let headers = [("Authorization", "Bearer secret")];
        let request = Request { method: "POST", address: &address, headers: &headers, body: &data };
        assert_eq!(WinHttp::default().send(&request).unwrap().status, 201);
        let (head, received) = server.join().unwrap();
        assert!(head.starts_with("POST /new HTTP/1.1") && head.contains("Content-Length: 3000000"), "{head}");
        assert!(head.contains("Authorization: Bearer secret") && received == data, "{head}");
    }

    #[test]
    fn error_pages_are_answers_too() {
        let (address, _server) = serve(vec![reply("404 Not Found", "", b"nope")]);
        let response = get(&WinHttp::default(), &format!("{address}/x"), &[]).unwrap();
        assert_eq!(response.status, 404);
    }

    #[test]
    fn where_a_redirect_leads_is_for_the_caller_to_decide() {
        let moved = reply("301 Moved Permanently", "Location: http://127.0.0.1:9/new\r\n", b"moved");
        let (address, _server) = serve(vec![moved]);
        let mut response = get(&WinHttp::default(), &format!("{address}/old"), &[]).unwrap();
        let mut body = String::new();
        response.body.read_to_string(&mut body).unwrap();
        assert_eq!((response.status, body.as_str()), (301, "moved"));
        assert!(response.headers.contains(&("Location".into(), "http://127.0.0.1:9/new".into())));
    }

    #[test]
    fn a_dead_server_counts_as_offline() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let error = get(&WinHttp::default(), &format!("http://127.0.0.1:{port}/"), &[]).err().unwrap();
        assert!(matches!(&error, Error::Offline(why) if why.contains("connect")), "{error}");
        let error = get(&WinHttp::default(), "http://does-not-exist.invalid/", &[]).err().unwrap();
        assert!(matches!(&error, Error::Offline(_)), "{error}");
    }

    #[test]
    fn a_connection_that_breaks_never_looks_like_a_complete_file() {
        let mut cut = reply("200 OK", "", &[7; 100_000]);
        cut.truncate(50_000);
        let (address, _server) = serve(vec![cut]);
        let mut response = get(&WinHttp::default(), &address, &[]).unwrap();
        let mut body = Vec::new();
        assert!(response.body.read_to_end(&mut body).is_err() || body.len() < 100_000);
    }

    #[test]
    fn several_downloads_can_run_at_once() {
        let http = WinHttp::default();
        thread::scope(|scope| {
            for n in 0..4u8 {
                let http = &http;
                scope.spawn(move || {
                    let (address, _server) = serve(vec![reply("200 OK", "", &vec![n; 200_000])]);
                    let mut body = Vec::new();
                    get(http, &address, &[]).unwrap().body.read_to_end(&mut body).unwrap();
                    assert!(body == vec![n; 200_000]);
                });
            }
        });
    }
}

use super::*;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Clone)]
pub(super) enum Source {
    Memory(Arc<Zeroizing<Vec<u8>>>),
    Encrypted {
        path: PathBuf,
        account: String,
        id: String,
        size: u64,
    },
}
impl Source {
    fn len(&self) -> u64 {
        match self {
            Self::Memory(bytes) => bytes.len() as u64,
            Self::Encrypted { size, .. } => *size,
        }
    }
    fn write(
        &self,
        stream: &mut TcpStream,
        start: u64,
        end: u64,
        stop: &AtomicBool,
    ) -> Result<(), String> {
        let mut position = start;
        let deadline = std::time::Instant::now() + Duration::from_secs(180);
        while position < end && !stop.load(Ordering::Acquire) {
            let count = (end - position).min(CHUNK as u64) as usize;
            match self {
                Self::Memory(bytes) => send(
                    stream,
                    &bytes[position as usize..position as usize + count],
                    stop,
                    deadline,
                )?,
                Self::Encrypted {
                    path,
                    account,
                    id,
                    size,
                } => {
                    let bytes =
                        Zeroizing::new(read_window(path, account, id, *size, position, count)?);
                    send(stream, &bytes, stop, deadline)?;
                }
            }
            position += count as u64;
        }
        Ok(())
    }
}
fn send(
    stream: &mut TcpStream,
    mut bytes: &[u8],
    stop: &AtomicBool,
    deadline: std::time::Instant,
) -> Result<(), String> {
    while !bytes.is_empty() {
        if stop.load(Ordering::Acquire) || std::time::Instant::now() > deadline {
            return Err("Media loopback response timed out".into());
        }
        match stream.write(bytes) {
            Ok(0) => return Err("Media loopback connection closed".into()),
            Ok(n) => bytes = &bytes[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                ()
            }
            Err(_) => return Err("Media loopback output failed".into()),
        }
    }
    Ok(())
}

pub(super) struct RangeServer {
    pub url: String,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl RangeServer {
    pub fn start(source: Source) -> Result<Self, String> {
        if source.len() == 0 || source.len() > MAX_MEDIA_BYTES {
            return Err("Invalid seekable media source size".into());
        }
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .map_err(|_| "Cannot open private media loopback source")?;
        listener
            .set_nonblocking(true)
            .map_err(|_| "Cannot configure private media loopback source")?;
        let host = listener
            .local_addr()
            .map_err(|_| "Cannot inspect private media loopback source")?
            .to_string();
        let token = random_id()?;
        let route = format!("/{token}");
        let url = format!("http://{host}{route}");
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let worker = std::thread::spawn(move || {
            let mut workers: Vec<std::thread::JoinHandle<()>> = Vec::new();
            while !stopped.load(Ordering::Acquire) {
                workers.retain(|worker| !worker.is_finished());
                match listener.accept() {
                    Ok((mut stream, address)) => {
                        if !address.ip().is_loopback()
                            || workers.len() >= 16
                            || stream
                                .set_read_timeout(Some(Duration::from_millis(250)))
                                .is_err()
                            || stream
                                .set_write_timeout(Some(Duration::from_millis(250)))
                                .is_err()
                        {
                            continue;
                        }
                        // FFmpeg can request a replacement range before it
                        // consumes the current response, so each connection
                        // must be served independently.
                        let source = source.clone();
                        let route = route.clone();
                        let host = host.clone();
                        let stopped = stopped.clone();
                        workers.push(std::thread::spawn(move || {
                            let _ = serve(&mut stream, &source, &route, &host, &stopped);
                        }));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    Err(_) => break,
                }
            }
            for worker in workers {
                let _ = worker.join();
            }
        });
        Ok(Self {
            url,
            stop,
            worker: Some(worker),
        })
    }
}
impl Drop for RangeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn window(value: Option<&str>, size: u64) -> Result<(u64, u64, bool), ()> {
    let Some(value) = value else {
        return Ok((0, size, false));
    };
    let range = value.strip_prefix("bytes=").ok_or(())?;
    if range.contains(',') {
        return Err(());
    }
    let (start, end) = range.split_once('-').ok_or(())?;
    let number = |s: &str| -> Result<u64, ()> {
        if s.is_empty() || s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(());
        }
        s.parse().map_err(|_| ())
    };
    if size == 0 {
        return Err(());
    }
    if start.is_empty() {
        let count = number(end)?;
        if count == 0 {
            return Err(());
        }
        return Ok((size.saturating_sub(count), size, true));
    }
    let start = number(start)?;
    if start >= size {
        return Err(());
    }
    let end = if end.is_empty() {
        size
    } else {
        number(end)?.min(size - 1) + 1
    };
    if end <= start {
        return Err(());
    }
    Ok((start, end, true))
}
fn response(stream: &mut TcpStream, status: &str, extra: &str, length: u64) -> Result<(), String> {
    write!(stream,"HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/octet-stream\r\nAccept-Ranges: bytes\r\nContent-Length: {length}\r\n{extra}\r\n").map_err(|_|"Media loopback response failed".into())
}
fn serve(
    stream: &mut TcpStream,
    source: &Source,
    route: &str,
    host: &str,
    stop: &AtomicBool,
) -> Result<(), String> {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut request = Vec::with_capacity(1024);
    let mut buffer = [0; 1024];
    let header_end = loop {
        if stop.load(Ordering::Acquire) || std::time::Instant::now() > deadline {
            return Err("Media loopback request timed out".into());
        }
        let n = match stream.read(&mut buffer) {
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(_) => return Err("Media loopback request failed".into()),
        };
        if n == 0 {
            return Err("Incomplete media loopback request".into());
        }
        if request.len() + n > 8192 {
            response(stream, "431 Request Header Fields Too Large", "", 0)?;
            return Ok(());
        }
        request.extend_from_slice(&buffer[..n]);
        if let Some(index) = request.windows(4).position(|v| v == b"\r\n\r\n") {
            break index;
        }
    };
    let Ok(text) = std::str::from_utf8(&request[..header_end]) else {
        response(stream, "400 Bad Request", "", 0)?;
        return Ok(());
    };
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or("").split_whitespace();
    let method = first.next().unwrap_or("");
    let path = first.next().unwrap_or("");
    let version = first.next().unwrap_or("");
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") || first.next().is_some() {
        response(stream, "400 Bad Request", "", 0)?;
        return Ok(());
    }
    if !matches!(method, "GET" | "HEAD") {
        response(stream, "405 Method Not Allowed", "Allow: GET, HEAD\r\n", 0)?;
        return Ok(());
    }
    if path.len() != route.len()
        || path
            .bytes()
            .zip(route.bytes())
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            != 0
    {
        response(stream, "404 Not Found", "", 0)?;
        return Ok(());
    }
    let mut range = None;
    let mut requested_host = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            response(stream, "400 Bad Request", "", 0)?;
            return Ok(());
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("Range") {
            if range.replace(value).is_some() {
                response(stream, "400 Bad Request", "", 0)?;
                return Ok(());
            }
        } else if name.eq_ignore_ascii_case("Host") {
            if requested_host.replace(value).is_some() {
                response(stream, "400 Bad Request", "", 0)?;
                return Ok(());
            }
        } else if name.eq_ignore_ascii_case("Origin")
            || name.eq_ignore_ascii_case("Transfer-Encoding")
            || (name.eq_ignore_ascii_case("Content-Length") && value != "0")
        {
            response(stream, "400 Bad Request", "", 0)?;
            return Ok(());
        }
    }
    if requested_host != Some(host) {
        response(stream, "404 Not Found", "", 0)?;
        return Ok(());
    }
    let size = source.len();
    let Ok((start, end, partial)) = window(range, size) else {
        response(
            stream,
            "416 Range Not Satisfiable",
            &format!("Content-Range: bytes */{size}\r\n"),
            0,
        )?;
        return Ok(());
    };
    let extra = if partial {
        format!("Content-Range: bytes {start}-{}/{size}\r\n", end - 1)
    } else {
        String::new()
    };
    response(
        stream,
        if partial {
            "206 Partial Content"
        } else {
            "200 OK"
        },
        &extra,
        end - start,
    )?;
    if method == "GET" {
        source.write(stream, start, end, stop)?
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request(server: &RangeServer, path: &str, extra: &str) -> Vec<u8> {
        let authority = server
            .url
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let mut stream = TcpStream::connect(authority).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {authority}\r\n{extra}\r\n"
        )
        .unwrap();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).unwrap();
        bytes
    }
    #[test]
    fn authenticated_loopback_serves_exact_bounded_ranges() {
        let server =
            RangeServer::start(Source::Memory(Arc::new(Zeroizing::new(b"abcdef".to_vec()))))
                .unwrap();
        let path = format!("/{}", server.url.rsplit('/').next().unwrap());
        let good = request(&server, &path, "Range: bytes=2-4\r\n");
        assert!(good.starts_with(b"HTTP/1.1 206"));
        assert!(good.ends_with(b"cde"));
        assert!(request(&server, "/wrong", "Range: bytes=0-1\r\n").starts_with(b"HTTP/1.1 404"));
        assert!(request(&server, &path, "Range: bytes=6-7\r\n").starts_with(b"HTTP/1.1 416"));
        assert!(request(&server, &path, "Range: bytes=0-1,3-4\r\n").starts_with(b"HTTP/1.1 416"));
    }
    #[test]
    fn range_parser_handles_suffix_and_overflow() {
        assert_eq!(window(Some("bytes=-2"), 6), Ok((4, 6, true)));
        assert_eq!(window(Some("bytes=2-999"), 6), Ok((2, 6, true)));
        assert!(window(Some("bytes=18446744073709551616-"), 6).is_err());
        assert!(window(Some("bytes=-0"), 6).is_err());
        assert!(window(Some("bytes=4-2"), 6).is_err());
    }
}

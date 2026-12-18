//! A single-use loopback response. No permanent HTTP server or network access.
use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
pub const URL: &str = "http://demo.ofdown.invalid/OFDown-Sample.bin";
pub const HASH: &str = "341aacac661ccb210720bedaa9ead5d668fe5ea41a73532fc147c71e34040df1";
const LEN: usize = 16 * 1024 * 1024;

pub(crate) fn serve(offset: usize, end: Option<usize>) -> super::Result<String> {
    let limit = end.unwrap_or(LEN);
    if offset >= limit || limit > LEN {
        return Err("示例偏移超出范围".into());
    }
    let listener = TcpListener::bind("127.0.0.1:0").map_err(super::io)?;
    let path = format!("/{}", uuid::Uuid::new_v4().simple());
    let url = format!("http://{}{path}", listener.local_addr().map_err(super::io)?);
    listener.set_nonblocking(true).map_err(super::io)?;
    thread::spawn(move || -> std::io::Result<()> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            let Ok((mut socket, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            socket.set_nonblocking(false)?;
            socket.set_read_timeout(Some(Duration::from_secs(2)))?;
            socket.set_write_timeout(Some(Duration::from_secs(120)))?;
            let mut request = vec![];
            while !request.ends_with(b"\r\n\r\n") && request.len() < 8192 {
                let mut c = [0];
                socket.read_exact(&mut c)?;
                request.push(c[0]);
            }
            let request = String::from_utf8_lossy(&request).to_lowercase();
            let suffix = end.map(|n| (n - 1).to_string()).unwrap_or_default();
            if !request.starts_with(&format!("get {path} "))
                || (offset > 0 && !request.contains(&format!("range: bytes={offset}-{suffix}\r\n")))
            {
                continue;
            }
            drop(listener);
            if offset == 0 {
                write!(socket, "HTTP/1.1 200 OK\r\n")?
            } else {
                write!(
                    socket,
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {offset}-{}/{LEN}\r\n",
                    limit - 1
                )?
            }
            write!(
                socket,
                "Content-Length: {}\r\nETag: \"ofdown-v1\"\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                limit - offset
            )?;
            let chunk: Vec<u8> = (0..65536).map(|n| (n + offset) as u8).collect();
            for pos in (offset..limit).step_by(chunk.len()) {
                socket.write_all(&chunk[..chunk.len().min(limit - pos)])?;
                thread::sleep(Duration::from_millis(42))
            }
            break;
        }
        Ok(())
    });
    Ok(url)
}

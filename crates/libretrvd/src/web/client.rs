//! The client that players start, served to the launcher at `/client/` from
//! `launcher.client.folder` (`crate::client_release`): the signed lists and the files they name,
//! and nothing else of that folder.

use std::collections::HashMap;
use std::io::SeekFrom;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use libretrv_admin::http::{Method, Request, Response};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::client_release::{SYSTEMS, is_sha256, list_name, object};
use crate::net::lock;

/// Downloads at once, apart from the endpoint's other requests, and of one address.
const DOWNLOADS: usize = 32;
const EACH: usize = 6;

/// A player who takes nothing for this long is let go.
const STALLED: Duration = Duration::from_secs(60);

/// The downloads that run, by address.
#[derive(Default)]
pub(super) struct Downloads(Mutex<HashMap<IpAddr, usize>>);

/// One of them, until it is dropped.
struct Slot<'a>(&'a Downloads, IpAddr);

impl Downloads {
    fn take(&self, client: IpAddr) -> Option<Slot<'_>> {
        let mut running = lock(&self.0);
        let all: usize = running.values().sum();
        let own = running.entry(client).or_default();
        if all >= DOWNLOADS || *own >= EACH {
            return None;
        }
        *own += 1;
        Some(Slot(self, client))
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut running = lock(&self.0.0);
        if let Some(own) = running.get_mut(&self.1) {
            *own -= 1;
        }
        running.retain(|_, own| *own > 0);
    }
}

/// The part of a request's path that names something of the client.
pub(super) fn asked(path: &str) -> Option<&str> {
    path.strip_prefix("/client/")
}

/// The place below the folder that `asked` names, and its type.
fn place(asked: &str) -> Option<(String, &'static str)> {
    if let Some(system) = SYSTEMS.iter().find(|system| list_name(system) == asked) {
        return Some((list_name(system), "application/json"));
    }
    let sha256 = asked.rsplit('/').next()?;
    let (sha256, packed) = match sha256.strip_suffix(".packed") {
        Some(sha256) => (sha256, ".packed"),
        None => (sha256, ""),
    };
    let place = is_sha256(sha256).then(|| format!("{}{packed}", object(sha256)))?;
    (place == asked).then_some((place, "application/octet-stream"))
}

/// Where the request wants a file of `size` to begin: `Range: bytes=<from>-`. Other ranges are
/// answered with the whole, which a client has to take.
fn from(request: &Request, size: u64) -> Option<u64> {
    let range = request.header("range")?.strip_prefix("bytes=")?;
    range
        .strip_suffix('-')?
        .parse()
        .ok()
        .filter(|from| *from < size)
}

/// Answers `request` for `asked` from `folder` on `stream`.
pub(super) async fn answer(
    downloads: &Downloads,
    folder: &Path,
    client: IpAddr,
    (request, asked): (&Request, &str),
    stream: &mut TcpStream,
) {
    let refuse = async |stream: &mut TcpStream, answer: Response| {
        let _ = stream.write_all(&answer.to_bytes()).await;
    };
    let found = place(asked).filter(|_| request.method == Method::Get);
    let Some((place, kind)) = found else {
        return refuse(stream, Response::text(404, "not found")).await;
    };
    let Some(_slot) = downloads.take(client) else {
        let busy = Response::text(503, "many players are downloading; try again soon");
        return refuse(stream, busy.with_header("Retry-After", "30")).await;
    };
    let opened = async {
        let file = File::open(folder.join(place)).await?;
        let size = file.metadata().await?.len();
        std::io::Result::Ok((file, size))
    };
    let Ok((mut file, size)) = opened.await else {
        return refuse(stream, Response::text(404, "not found")).await;
    };
    let from = from(request, size);
    let (status, range) = match from {
        Some(from) => (
            "206 Partial Content",
            format!("Content-Range: bytes {from}-{}/{size}\r\n", size - 1),
        ),
        None => ("200 OK", String::new()),
    };
    let from = from.unwrap_or_default();
    if file.seek(SeekFrom::Start(from)).await.is_err() {
        return;
    }
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{range}\
         Accept-Ranges: bytes\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        size - from
    );
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    let (mut file, mut part) = (file.take(size - from), vec![0; 1 << 16]);
    while let Ok(read @ 1..) = file.read(&mut part).await {
        let sent = tokio::time::timeout(STALLED, stream.write_all(&part[..read])).await;
        if !matches!(sent, Ok(Ok(()))) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_a_release_holds_is_served() {
        let sha256 = "ab".repeat(32);
        for good in [
            "client-linux-x86_64.json".to_owned(),
            format!("objects/ab/{sha256}"),
            format!("objects/ab/{sha256}.packed"),
        ] {
            assert_eq!(place(&good).unwrap().0, good);
        }
        for bad in [
            String::new(),
            "client-other.json".to_owned(),
            "../trvd.yaml".to_owned(),
            format!("objects/cd/{sha256}"),
            format!("objects/../objects/ab/{sha256}"),
            format!("objects/ab/{}", sha256.to_uppercase()),
            format!("objects/ab/{sha256}.new1"),
        ] {
            assert_eq!(place(&bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn a_file_is_served_whole_and_from_where_a_download_stopped() {
        let folder = tempfile::tempdir().unwrap();
        crate::client_release::tests::make(folder.path(), "2026.12.29", 1, "a program");
        let list = std::fs::read_to_string(folder.path().join("client-linux-x86_64.json"));
        let list: serde_json::Value = serde_json::from_str(&list.unwrap()).unwrap();
        let program = object(list["files"][0]["sha256"].as_str().unwrap());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let ask = async |path: &str, range: &str| {
            let mut stream = TcpStream::connect(endpoint).await.unwrap();
            let request = format!("GET /client/{path} HTTP/1.1\r\nHost: x\r\n{range}\r\n");
            stream.write_all(request.as_bytes()).await.unwrap();
            let (mut served, peer) = listener.accept().await.unwrap();
            let request = libretrv_admin::http::read_request(&mut served)
                .await
                .unwrap();
            let downloads = Downloads::default();
            let what = (&request, asked(&request.path).unwrap());
            answer(&downloads, folder.path(), peer.ip(), what, &mut served).await;
            drop(served);
            let mut text = String::new();
            stream.read_to_string(&mut text).await.unwrap();
            let (head, body) = text.split_once("\r\n\r\n").unwrap();
            (head.to_owned(), body.to_owned())
        };
        let (head, body) = ask(&program, "").await;
        assert!(head.starts_with("HTTP/1.1 200 ") && head.contains("Content-Length: 9\r\n"));
        assert_eq!(body, "a program");
        let (head, body) = ask(&program, "Range: bytes=2-\r\n").await;
        assert!(head.starts_with("HTTP/1.1 206 ") && head.contains("bytes 2-8/9\r\n"));
        assert_eq!(body, "program");
        let (_, body) = ask("client-linux-x86_64.json", "").await;
        assert!(body.contains("2026.12.29"));
        let (head, _) = ask("trvd.yaml", "").await;
        assert!(head.starts_with("HTTP/1.1 404 "));
    }

    #[test]
    fn one_address_leaves_room_for_others() {
        let downloads = Downloads::default();
        let ip = |last| IpAddr::from([203, 0, 113, last]);
        let own: Vec<_> = (0..EACH).map(|_| downloads.take(ip(1)).unwrap()).collect();
        assert!(downloads.take(ip(1)).is_none());
        let other = downloads.take(ip(2));
        assert!(other.is_some());
        drop(own);
        assert!(downloads.take(ip(1)).is_some());
        drop(other);
        assert!(lock(&downloads.0).is_empty());
    }
}

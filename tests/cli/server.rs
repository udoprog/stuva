//! A server with just enough of the GitHub API.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub struct Asset {
    name: String,
    data: Vec<u8>,
    pub digest: Option<String>,
}

impl Asset {
    pub fn new(name: &str, data: Vec<u8>) -> Self {
        Self {
            name: name.to_owned(),
            digest: Some(format!("sha256:{}", hex(&data))),
            data,
        }
    }
}

fn hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Default)]
struct State {
    /// Releases by repository, with the latest one first.
    releases: BTreeMap<String, Vec<Value>>,
    files: BTreeMap<String, Vec<u8>>,
    downloads: usize,
    /// Accepted Bearer tokens (if set, other tokens receive 401).
    valid_tokens: Vec<String>,
    /// Whether the API compresses what it responds with, if asked to.
    compress: bool,
    /// Bearer tokens seen on incoming API requests.
    seen_auth: Vec<Option<String>>,
}

pub struct Server {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    closed: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Server {
    /// Some tests start hundreds of servers, and the threads of those that are
    /// left running add up to more than macOS allows.
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);

        // It only notices once there is another connection.
        if TcpStream::connect(self.addr).is_ok()
            && let Some(thread) = self.thread.take()
        {
            _ = thread.join();
        }
    }
}

impl Server {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::<Mutex<State>>::default();

        let closed = Arc::<AtomicBool>::default();

        let shared = state.clone();
        let stop = closed.clone();

        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                if stop.load(Ordering::SeqCst) {
                    break;
                }

                let shared = shared.clone();
                thread::spawn(move || serve(stream.unwrap(), &shared));
            }
        });

        Self {
            addr,
            state,
            closed,
            thread: Some(thread),
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}/{path}", self.addr)
    }

    /// The number of files which have been downloaded.
    pub fn downloads(&self) -> usize {
        self.state.lock().unwrap().downloads
    }

    /// Register a valid GitHub Bearer token for API requests.
    pub fn accept_token(&self, token: &str) {
        self.state
            .lock()
            .unwrap()
            .valid_tokens
            .push(token.to_owned());
    }

    /// Return the Bearer tokens observed on `/api/...` requests so far.
    pub fn seen_auth(&self) -> Vec<Option<String>> {
        self.state.lock().unwrap().seen_auth.clone()
    }

    /// Compress what the API responds with, for those that ask for it.
    pub fn compress(&self) {
        self.state.lock().unwrap().compress = true;
    }

    pub fn file(&self, name: &str, data: Vec<u8>) {
        let mut state = self.state.lock().unwrap();
        state.files.insert(name.to_owned(), data);
    }

    pub fn release(&self, repo: &str, tag: &str, assets: Vec<Asset>) {
        self.release_with(repo, tag, false, assets);
    }

    pub fn release_with(&self, repo: &str, tag: &str, prerelease: bool, assets: Vec<Asset>) {
        let mut list = Vec::new();

        for asset in assets {
            let name = format!("{repo}/{tag}/{}", asset.name);

            list.push(json!({
                "name": asset.name,
                "browser_download_url": self.url(&format!("files/{name}")),
                "size": asset.data.len(),
                "digest": asset.digest,
            }));

            self.file(&name, asset.data);
        }

        let mut state = self.state.lock().unwrap();
        let releases = state.releases.entry(repo.to_owned()).or_default();

        releases.insert(
            0,
            json!({ "tag_name": tag, "prerelease": prerelease, "assets": list }),
        );
    }
}

fn serve(mut stream: TcpStream, state: &Mutex<State>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request = String::new();
    reader.read_line(&mut request).unwrap();

    let mut matches = None;
    let mut auth = None;
    let mut gzip = false;

    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();

        if line.trim().is_empty() {
            break;
        }

        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("if-none-match") {
                matches = Some(value.trim().to_owned());
            } else if name.eq_ignore_ascii_case("authorization") {
                auth = value.trim().strip_prefix("Bearer ").map(str::to_owned);
            } else if name.eq_ignore_ascii_case("accept-encoding") {
                gzip = value.contains("gzip");
            }
        }
    }

    let path = request.split(' ').nth(1).unwrap_or_default();
    let (path, query) = path.split_once('?').unwrap_or((path, ""));

    let mut state = state.lock().unwrap();
    let mut etag = String::new();
    let mut unauthorized = false;

    let found = if let Some(name) = path.strip_prefix("/files/") {
        let file = state.files.get(name).cloned();
        etag = file.as_deref().map(hex).unwrap_or_default();

        if file.is_some() && matches.as_ref() != Some(&format!("\"{etag}\"")) {
            state.downloads += 1;
        }

        file
    } else {
        state.seen_auth.push(auth.clone());

        if let Some(token) = &auth
            && !state.valid_tokens.is_empty()
            && !state.valid_tokens.iter().any(|valid| valid == token)
        {
            unauthorized = true;
            None
        } else if path == "/api/rate_limit" {
            let limit = if auth.is_some() { 5000 } else { 60 };
            let body = json!({
                "resources": {
                    "core": {
                        "limit": limit,
                        "remaining": limit,
                    }
                }
            });
            Some(body.to_string().into_bytes())
        } else {
            api(&state, path, query).map(|value| value.to_string().into_bytes())
        }
    };

    // Files are sent as they are, which clients must not have to ask for.
    assert!(!gzip || path.starts_with("/api/"), "{path}");
    gzip &= state.compress;
    drop(state);

    let (status, body) = match found {
        _ if unauthorized => ("401 Unauthorized", Vec::new()),
        Some(..) if matches == Some(format!("\"{etag}\"")) => ("304 Not Modified", Vec::new()),
        Some(body) => ("200 OK", body),
        None => ("404 Not Found", Vec::new()),
    };

    let (encoding, body) = if gzip {
        let mut out = GzEncoder::new(Vec::new(), Compression::fast());
        out.write_all(&body).unwrap();
        ("Content-Encoding: gzip\r\n", out.finish().unwrap())
    } else {
        ("", body)
    };

    write!(
        stream,
        "HTTP/1.1 {status}\r\n{encoding}Content-Length: {}\r\nETag: \"{etag}\"\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .unwrap();

    stream.write_all(&body).unwrap();
}

fn api(state: &State, path: &str, query: &str) -> Option<Value> {
    let rest = path.strip_prefix("/api/repos/")?;
    let (repo, what) = rest.split_once("/releases")?;
    let releases = state.releases.get(repo)?;

    match what {
        "" => {
            let number = |name: &str| {
                query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
                    .map(|value| value.parse::<usize>().unwrap())
            };

            let size = number("per_page").unwrap_or(30);
            let skipped = (number("page").unwrap_or(1) - 1) * size;
            let page = releases.iter().skip(skipped).take(size).cloned();
            Some(Value::from(page.collect::<Vec<_>>()))
        }
        "/latest" => releases
            .iter()
            .find(|release| release["prerelease"] == false)
            .cloned(),
        _ => {
            let tag = what
                .strip_prefix("/tags/")?
                .replace("%2E", ".")
                .replace("%2D", "-")
                .replace("%2F", "/")
                .replace("%40", "@");
            releases
                .iter()
                .find(|release| release["tag_name"] == tag.as_str())
                .cloned()
        }
    }
}

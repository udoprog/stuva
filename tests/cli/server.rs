//! A server with just enough of the GitHub API.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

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
}

pub struct Server {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
}

impl Server {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::<Mutex<State>>::default();

        let shared = state.clone();

        thread::spawn(move || {
            for stream in listener.incoming() {
                let shared = shared.clone();
                thread::spawn(move || serve(stream.unwrap(), &shared));
            }
        });

        Self { addr, state }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}/{path}", self.addr)
    }

    /// The number of files which have been downloaded.
    pub fn downloads(&self) -> usize {
        self.state.lock().unwrap().downloads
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

    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();

        if line.trim().is_empty() {
            break;
        }

        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("if-none-match")
        {
            matches = Some(value.trim().to_owned());
        }
    }

    let path = request.split(' ').nth(1).unwrap_or_default();
    let (path, _) = path.split_once('?').unwrap_or((path, ""));

    let mut state = state.lock().unwrap();
    let mut etag = String::new();

    let found = if let Some(name) = path.strip_prefix("/files/") {
        let file = state.files.get(name).cloned();
        etag = file.as_deref().map(hex).unwrap_or_default();

        if file.is_some() && matches.as_ref() != Some(&format!("\"{etag}\"")) {
            state.downloads += 1;
        }

        file
    } else {
        api(&state, path).map(|value| value.to_string().into_bytes())
    };

    drop(state);

    let (status, body) = match found {
        Some(..) if matches == Some(format!("\"{etag}\"")) => ("304 Not Modified", Vec::new()),
        Some(body) => ("200 OK", body),
        None => ("404 Not Found", Vec::new()),
    };

    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nETag: \"{etag}\"\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .unwrap();

    stream.write_all(&body).unwrap();
}

fn api(state: &State, path: &str) -> Option<Value> {
    let rest = path.strip_prefix("/api/repos/")?;
    let (repo, what) = rest.split_once("/releases")?;
    let releases = state.releases.get(repo)?;

    match what {
        "" => Some(Value::from(releases.clone())),
        "/latest" => releases
            .iter()
            .find(|release| release["prerelease"] == false)
            .cloned(),
        _ => {
            let tag = what
                .strip_prefix("/tags/")?
                .replace("%2E", ".")
                .replace("%2D", "-");
            releases
                .iter()
                .find(|release| release["tag_name"] == tag.as_str())
                .cloned()
        }
    }
}

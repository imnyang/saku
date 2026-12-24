use super::*;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::sync::Arc;

pub type Requests = Arc<Mutex<Vec<String>>>;
pub type RequestLog = Arc<Mutex<Vec<TestRequest>>>;

#[derive(Debug, Clone)]
pub struct TestRequest {
    pub path: String,
    pub headers: HashMap<String, String>,
}

impl TestRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

/// One response served by [`serve_with`]. Chain the builder methods to
/// enable ranges, conditional requests or a mid-stream disconnect.
#[derive(Debug, Clone)]
pub struct TestRoute {
    status: u16,
    body: Vec<u8>,
    headers: Vec<(String, String)>,
    support_range: bool,
    range_start_override: Option<usize>,
    not_modified_if_since: Option<String>,
    drop_after: Option<usize>,
    drop_remaining: usize,
}

impl TestRoute {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            body: body.into(),
            headers: Vec::new(),
            support_range: false,
            range_start_override: None,
            not_modified_if_since: None,
            drop_after: None,
            drop_remaining: 0,
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn ranges(mut self) -> Self {
        self.support_range = true;
        self
    }

    /// Answer range requests with a 206 that starts at `start` instead of
    /// the requested offset.
    pub fn wrong_range_start(mut self, start: usize) -> Self {
        self.range_start_override = Some(start);
        self
    }

    /// Answer 304 when the request carries exactly this `If-Modified-Since`.
    pub fn not_modified_if_since(mut self, date: &str) -> Self {
        self.not_modified_if_since = Some(date.to_string());
        self
    }

    /// Send only `bytes` bytes with the full `Content-Length` and close the
    /// connection, up to `times` requests.
    pub fn drop_after(mut self, bytes: usize, times: usize) -> Self {
        self.drop_after = Some(bytes);
        self.drop_remaining = times;
        self
    }
}

struct RouteState {
    status: u16,
    body: Vec<u8>,
    headers: Vec<(String, String)>,
    support_range: bool,
    range_start_override: Option<usize>,
    not_modified_if_since: Option<String>,
    drop_after: Option<usize>,
    drop_remaining: usize,
}

/// Serves fixed `path -> (status, body)` responses on localhost. For
/// redirects the body is the target location.
pub fn serve(files: Vec<(&str, u16, Vec<u8>)>) -> (Url, Requests) {
    let routes = files
        .into_iter()
        .map(|(path, status, body)| (path, TestRoute::new(status, body)))
        .collect();
    let requests = Requests::default();
    let url = serve_inner(routes, Some(requests.clone()), None);
    (url, requests)
}

/// Like [`serve`], but routes can configure headers, ranges, conditional
/// requests and failures, and the returned log includes request headers.
pub fn serve_with(files: Vec<(&str, TestRoute)>) -> (Url, RequestLog) {
    let requests = RequestLog::default();
    let url = serve_inner(files, None, Some(requests.clone()));
    (url, requests)
}

fn serve_inner(
    files: Vec<(&str, TestRoute)>,
    paths: Option<Requests>,
    log: Option<RequestLog>,
) -> Url {
    let states: Arc<HashMap<String, Arc<Mutex<RouteState>>>> = Arc::new(
        files
            .into_iter()
            .map(|(path, route)| {
                let state = RouteState {
                    status: route.status,
                    body: route.body,
                    headers: route.headers,
                    support_range: route.support_range,
                    range_start_override: route.range_start_override,
                    not_modified_if_since: route.not_modified_if_since,
                    drop_after: route.drop_after,
                    drop_remaining: route.drop_remaining,
                };
                (path.to_string(), Arc::new(Mutex::new(state)))
            })
            .collect(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (states, paths, log) = (states.clone(), paths.clone(), log.clone());
            std::thread::spawn(move || handle(&states, paths, log, stream));
        }
    });
    Url::parse(&url).unwrap()
}

fn handle(
    states: &HashMap<String, Arc<Mutex<RouteState>>>,
    paths: Option<Requests>,
    log: Option<RequestLog>,
    stream: std::net::TcpStream,
) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let path = line.split(' ').nth(1).unwrap_or("/").to_string();
    let mut headers = HashMap::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    if let Some(paths) = &paths {
        paths.lock().unwrap().push(path.clone());
    }
    if let Some(log) = &log {
        log.lock().unwrap().push(TestRequest {
            path: path.clone(),
            headers: headers.clone(),
        });
    }

    let (mut status, mut body, mut response_headers, drop_now) =
        match states.get(&path).map(|state| state.lock().unwrap()) {
            Some(mut state) => {
                let drop_now = state.drop_after.is_some() && state.drop_remaining > 0;
                if drop_now {
                    state.drop_remaining -= 1;
                }
                (
                    state.status,
                    state.body.clone(),
                    state.headers.clone(),
                    (state.drop_after, drop_now),
                )
            }
            None => (404, Vec::new(), Vec::new(), (None, false)),
        };
    let (drop_after, drop_now) = (drop_now.0, drop_now.1);

    let route = states.get(&path).map(|state| state.lock().unwrap());
    let support_range = route.as_ref().is_some_and(|state| state.support_range);
    let range_start_override = route.as_ref().and_then(|state| state.range_start_override);
    let not_modified = route
        .as_ref()
        .and_then(|state| state.not_modified_if_since.clone());
    drop(route);

    if status == 200
        && not_modified.is_some_and(|date| {
            headers.get("if-modified-since").map(String::as_str) == Some(date.as_str())
        })
    {
        status = 304;
        body.clear();
    }

    let original_len = body.len();
    if status == 200
        && support_range
        && let Some(range) = headers.get("range")
        && let Some(start) = range_start(range)
    {
        let start = range_start_override.unwrap_or(start);
        if start < original_len {
            let rest = body.split_off(start);
            response_headers.push((
                "Content-Range".into(),
                format!("bytes {start}-{}/{original_len}", original_len - 1),
            ));
            response_headers.push(("Accept-Ranges".into(), "bytes".into()));
            status = 206;
            body = rest;
        } else {
            status = 416;
            body.clear();
            response_headers.push(("Content-Range".into(), format!("bytes */{original_len}")));
        }
    }

    if (300..=399).contains(&status)
        && !response_headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("location"))
    {
        response_headers.push((
            "Location".into(),
            String::from_utf8_lossy(&body).into_owned(),
        ));
    }

    let mut content_length = body.len();
    if status == 200
        && drop_now
        && let Some(cut) = drop_after
    {
        content_length = original_len;
        body.truncate(cut);
    }

    let mut stream = reader.into_inner();
    let mut head =
        format!("HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Length: {content_length}\r\n");
    for (name, value) in response_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
}

fn range_start(value: &str) -> Option<usize> {
    value
        .strip_prefix("bytes=")?
        .split(',')
        .next()?
        .split('-')
        .next()?
        .parse()
        .ok()
}

pub fn sha256(data: &[u8]) -> Checksum {
    let mut hasher = Hasher::Sha256(Sha256::new());
    hasher.update(data);
    Checksum::new("sha256", &hasher.finish()).unwrap()
}

pub fn settings() -> Settings {
    Settings {
        max_connections: 4,
        ..Settings::default()
    }
}

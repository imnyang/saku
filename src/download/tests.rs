use super::testing::*;
use super::*;

fn fetch(job: &Job) -> Result<(), FetchError> {
    runtime()
        .unwrap()
        .block_on(async { Fetcher::new(settings()).unwrap().file(job, &|_| {}).await })
}

fn job(urls: Vec<Url>, target: &Path, content: &[u8]) -> Job {
    Job {
        name: "a.rpm".into(),
        urls,
        target: target.to_path_buf(),
        checksum: Some(sha256(content)),
        size: Some(content.len() as u64),
    }
}

#[test]
fn hashes_known_vector() {
    assert_eq!(
        sha256(b"abc").hex,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn falls_over_to_mirror_with_good_content() {
    let (bad, _) = serve(vec![("/a.rpm", 200, b"evil!!!".to_vec())]);
    let (missing, _) = serve(vec![]);
    let (good, _) = serve(vec![
        ("/a.rpm", 302, b"/real.rpm".to_vec()),
        ("/real.rpm", 200, b"payload".to_vec()),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("x86_64/a.rpm");
    let urls = [bad, missing, good]
        .iter()
        .map(|base| base.join("a.rpm").unwrap())
        .collect();

    fetch(&job(urls, &target, b"payload")).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"payload");
}

#[test]
fn never_leaves_unverified_or_partial_files() {
    for body in [&b"evil!!!"[..], b"payload and more", b"pay"] {
        let (base, _) = serve(vec![("/a.rpm", 200, body.to_vec())]);
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.rpm");
        let job = job(vec![base.join("a.rpm").unwrap()], &target, b"payload");

        assert!(fetch(&job).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[test]
fn reuses_a_fast_mirror_instead_of_probing_untried_ones() {
    let fetcher = Fetcher::new(settings()).unwrap();
    let urls: Vec<Url> = ["http://fast/a", "http://untried/a"]
        .iter()
        .map(|url| Url::parse(url).unwrap())
        .collect();

    assert_eq!(fetcher.claim_mirror(&urls), 0);
    fetcher.release_mirror(&urls[0], Some((1_000_000, Duration::from_millis(20))));

    assert_eq!(fetcher.claim_mirror(&urls), 0);
}

#[test]
fn prefers_fast_mirrors_after_trying_each() {
    let fetcher = Fetcher::new(settings()).unwrap();
    let urls: Vec<Url> = ["http://slow/a", "http://fast/a", "http://broken/a"]
        .iter()
        .map(|url| Url::parse(url).unwrap())
        .collect();
    let claims: Vec<usize> = (0..3).map(|_| fetcher.claim_mirror(&urls)).collect();
    assert_eq!(claims, [0, 1, 2]);

    let second = Duration::from_secs(1);
    fetcher.release_mirror(&urls[0], Some((1_000_000, second)));
    fetcher.release_mirror(&urls[1], Some((20_000_000, second)));
    fetcher.release_mirror(&urls[2], None);
    let claims: Vec<usize> = (0..5).map(|_| fetcher.claim_mirror(&urls)).collect();
    assert_eq!(claims, [1; 5]);
}

#[test]
fn proxies_do_not_disable_downloads_but_overrides_and_throttling_do() {
    let settings = settings();
    assert!(settings.enabled_with(None));
    assert!(settings.enabled_with(Some(std::ffi::OsStr::new(""))));
    assert!(!settings.enabled_with(Some(std::ffi::OsStr::new("libzypp"))));
    let throttled = Settings {
        throttled: true,
        ..settings
    };
    assert!(!throttled.enabled_with(None));
}

#[test]
fn resumes_interrupted_download_with_range() {
    let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let (base, requests) = serve_with(vec![(
        "/a.rpm",
        TestRoute::new(200, content.to_vec())
            .ranges()
            .drop_after(10, 1),
    )]);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("a.rpm");

    fetch(&job(vec![base.join("a.rpm").unwrap()], &target, content)).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), content);

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].header("range"), None);
    assert_eq!(requests[1].header("range"), Some("bytes=10-"));
}

#[test]
fn ignores_range_response_and_restarts_full_download() {
    let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let (base, requests) = serve_with(vec![(
        "/a.rpm",
        TestRoute::new(200, content.to_vec()).drop_after(10, 1),
    )]);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("a.rpm");

    fetch(&job(vec![base.join("a.rpm").unwrap()], &target, content)).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), content);

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].header("range"), Some("bytes=10-"));
}

#[test]
fn rejects_checksum_mismatch_after_resumed_download() {
    // The resume succeeds at the HTTP level, but the assembled file has
    // the wrong tail and must never be persisted.
    let (base, _) = serve_with(vec![(
        "/a.rpm",
        TestRoute::new(200, b"0123456789wrong-tail".to_vec())
            .ranges()
            .drop_after(10, 1),
    )]);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("a.rpm");
    let job = job(
        vec![base.join("a.rpm").unwrap()],
        &target,
        b"0123456789right-tail",
    );
    assert!(fetch(&job).is_err());
    assert!(!target.exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn redirect_policy_rejects_downgrades_and_non_http_schemes() {
    let https = Url::parse("https://example.test/repo/a.rpm").unwrap();
    let http = Url::parse("http://example.test/repo/a.rpm").unwrap();

    assert!(matches!(
        redirect_target(&https, "http://mirror.test/a.rpm"),
        Err(FetchError::Redirect)
    ));
    assert!(matches!(
        redirect_target(&https, "file:///etc/passwd"),
        Err(FetchError::Redirect)
    ));
    assert!(matches!(
        redirect_target(&https, "ftp://mirror.test/a.rpm"),
        Err(FetchError::Redirect)
    ));
    assert!(matches!(
        redirect_target(&http, "file:///etc/passwd"),
        Err(FetchError::Redirect)
    ));
    assert!(matches!(
        redirect_target(&http, "javascript:alert(1)"),
        Err(FetchError::Redirect)
    ));

    assert_eq!(
        redirect_target(&https, "/other/a.rpm").unwrap().as_str(),
        "https://example.test/other/a.rpm"
    );
    assert_eq!(
        redirect_target(&http, "https://mirror.test/a.rpm")
            .unwrap()
            .as_str(),
        "https://mirror.test/a.rpm"
    );
    assert_eq!(
        redirect_target(&http, "/other/a.rpm").unwrap().as_str(),
        "http://example.test/other/a.rpm"
    );
}

#[test]
fn rejects_http_redirect_to_file_scheme() {
    let (base, requests) = serve(vec![("/a.rpm", 302, b"file:///etc/passwd".to_vec())]);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("a.rpm");

    let result = fetch(&job(vec![base.join("a.rpm").unwrap()], &target, b"payload"));
    assert!(matches!(result, Err(FetchError::Redirect)));
    assert!(!target.exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    assert_eq!(*requests.lock().unwrap(), ["/a.rpm"]);
}

#[test]
fn redirect_loop_is_bounded_by_limit() {
    let (base, requests) = serve(vec![("/loop", 302, b"/loop".to_vec())]);
    let url = base.join("loop").unwrap();
    let result = runtime()
        .unwrap()
        .block_on(Fetcher::new(settings()).unwrap().bytes(&url, 1024));

    assert!(matches!(result, Err(FetchError::Redirect)));
    assert_eq!(requests.lock().unwrap().len(), MAX_REDIRECTS + 1);
}

#[test]
fn discards_resume_with_wrong_content_range_and_restarts() {
    let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let (base, requests) = serve_with(vec![(
        "/a.rpm",
        TestRoute::new(200, content.to_vec())
            .ranges()
            .wrong_range_start(0)
            .drop_after(10, 1),
    )]);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("a.rpm");
    let job = job(vec![base.join("a.rpm").unwrap()], &target, content);

    fetch(&job).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), content);
    assert!(job.checksum.as_ref().unwrap().matches_file(&target));

    let requests = requests.lock().unwrap();
    let ranges: Vec<_> = requests.iter().map(|r| r.header("range")).collect();
    assert_eq!(ranges, [None, Some("bytes=10-"), None]);
}

#[test]
fn checksum_failure_after_resume_falls_back_to_next_mirror() {
    let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut corrupt = content.to_vec();
    corrupt[10..].fill(b'X');
    let (bad, bad_requests) = serve_with(vec![(
        "/a.rpm",
        TestRoute::new(200, corrupt).ranges().drop_after(10, 1),
    )]);
    let (good, good_requests) = serve_with(vec![("/a.rpm", TestRoute::new(200, content.to_vec()))]);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("a.rpm");
    let job = job(
        vec![bad.join("a.rpm").unwrap(), good.join("a.rpm").unwrap()],
        &target,
        content,
    );

    fetch(&job).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), content);
    assert!(job.checksum.as_ref().unwrap().matches_file(&target));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

    let requests = bad_requests.lock().unwrap();
    let ranges: Vec<_> = requests.iter().map(|r| r.header("range")).collect();
    assert_eq!(ranges, [None, Some("bytes=10-")]);
    assert_eq!(
        good_requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.path.as_str())
            .collect::<Vec<_>>(),
        ["/a.rpm"]
    );
}

#[test]
fn conditional_request_follows_redirect_and_accepts_not_modified() {
    let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let date = http_date(modified).unwrap();
    let (base, requests) = serve_with(vec![
        ("/old", TestRoute::new(302, b"/new".to_vec())),
        (
            "/new",
            TestRoute::new(200, b"fresh".to_vec())
                .header("Last-Modified", &date)
                .not_modified_if_since(&date),
        ),
    ]);
    let fetcher = Fetcher::new(settings()).unwrap();
    let url = base.join("old").unwrap();
    let result = runtime()
        .unwrap()
        .block_on(fetcher.bytes_if_modified_since(&url, 1024, Some(modified)))
        .unwrap();
    assert!(result.is_none());

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert_eq!(request.header("if-modified-since"), Some(date.as_str()));
    }
}

#[test]
fn formats_http_dates() {
    let time = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    assert_eq!(
        http_date(time).as_deref(),
        Some("Tue, 14 Nov 2023 22:13:20 GMT")
    );
    assert_eq!(
        http_date(UNIX_EPOCH).as_deref(),
        Some("Thu, 01 Jan 1970 00:00:00 GMT")
    );
    assert_eq!(http_date(UNIX_EPOCH - Duration::from_secs(1)), None);
}
#[test]
fn mirror_404_wins_over_unreachable_mirror_for_optional_files() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = format!("http://{}/", listener.local_addr().unwrap());
    drop(listener);
    let (base, _) = serve(vec![]);
    let urls = vec![
        Url::parse(&format!("{dead}repomd.xml.asc")).unwrap(),
        base.join("repomd.xml.asc").unwrap(),
    ];
    let result = runtime().unwrap().block_on(async {
        Fetcher::new(settings())
            .unwrap()
            .bytes_from(&urls, 1024)
            .await
    });
    assert!(matches!(result, Err(FetchError::NotFound)));
}

#[test]
fn fetch_url_downloads_without_checksum_and_reports_content_length() {
    struct Recorder(Vec<crate::backend::Event>);
    impl EventSink for Recorder {
        fn emit(&mut self, event: &crate::backend::Event) {
            self.0.push(event.clone());
        }
    }

    let (base, requests) = serve(vec![("/direct.rpm", 200, b"direct".to_vec())]);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("direct.rpm");
    let mut events = Recorder(Vec::new());

    fetch_url(&base.join("direct.rpm").unwrap(), &target, &mut events).unwrap();

    assert_eq!(std::fs::read(&target).unwrap(), b"direct");
    assert_eq!(*requests.lock().unwrap(), ["/direct.rpm"]);
    assert!(events.0.iter().any(|event| matches!(
        event,
        crate::backend::Event::DownloadProgress {
            received: 6,
            total: 6,
            ..
        }
    )));
}

#[test]
fn fetch_url_leaves_no_file_when_download_fails() {
    struct Sink;
    impl EventSink for Sink {
        fn emit(&mut self, _event: &crate::backend::Event) {}
    }

    let (base, _) = serve(vec![]);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("missing.rpm");

    let err = fetch_url(&base.join("missing.rpm").unwrap(), &target, &mut Sink).unwrap_err();
    assert!(matches!(err, FetchError::NotFound));
    assert!(!target.exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

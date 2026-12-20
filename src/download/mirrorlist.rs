//! Repository mirrorlist and metalink resolution.
//!
//! A repository may configure several base URLs, a mirrorlist URL, or a
//! metalink URL. libzypp understands all of them; this module implements the
//! subset saku's fast path can safely handle: HTTP(S) URLs without embedded
//! credentials or query parameters, bounded downloads, and either a plain-text
//! URL list, a metalink4 document or libzypp's JSON mirror list.
//!
//! When a mirrorlist cannot be fetched or parsed and configured base URLs are
//! available, those base URLs are used as fallback (like libzypp does).
//! Otherwise the error is returned so the caller can leave the repository to
//! libzypp.

use reqwest::Url;

use super::{FetchError, Fetcher, log};
use crate::metalink::Metalink;

/// Upper bound for a downloaded mirrorlist or metalink document.
pub const MIRRORLIST_LIMIT: usize = 4 * 1024 * 1024;

/// Whether `url` is safe for the plain HTTP download layer. Credentials and
/// query parameters require libzypp's transfer options, so they are rejected.
pub(crate) fn is_plain_http_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn ensure_trailing_slash(url: &mut Url) {
    if !url.path().ends_with('/') {
        let mut path = url.path().to_string();
        path.push('/');
        url.set_path(&path);
    }
}

/// Parse a plain HTTP(S) URL without altering its path, e.g. a mirrorlist URL.
pub(crate) fn parse_http_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw.trim()).ok()?;
    is_plain_http_url(&url).then_some(url)
}

/// Parse and normalize one repository base URL.
pub(crate) fn parse_base_url(raw: &str) -> Option<Url> {
    let mut url = parse_http_url(raw)?;
    ensure_trailing_slash(&mut url);
    Some(url)
}

/// Parse a URL from a mirrorlist/metalink into a repository base URL.
///
/// libzypp truncates mirrorlist entries at `repodata/repomd.xml`, because
/// metalinks usually name the file rather than the repository directory.
fn parse_mirror_origin(raw: &str) -> Option<Url> {
    let mut url = parse_http_url(raw)?;
    if let Some(pos) = url.path().find("repodata/repomd.xml") {
        let path = url.path()[..pos].to_string();
        url.set_path(&path);
    }
    ensure_trailing_slash(&mut url);
    Some(url)
}

fn push_unique(urls: &mut Vec<Url>, url: Url) {
    if !urls
        .iter()
        .any(|existing| existing.as_str() == url.as_str())
    {
        urls.push(url);
    }
}

/// Resolve configured base URLs and an optional mirrorlist/metalink URL into
/// download origins. Base URLs come first, followed by mirrorlist entries in
/// their advertised order.
pub(crate) async fn origins(
    fetcher: &Fetcher,
    base_urls: &[String],
    mirrorlist: Option<&str>,
) -> Result<Vec<Url>, FetchError> {
    let mut origins = Vec::new();
    for raw in base_urls {
        match parse_base_url(raw) {
            Some(url) => push_unique(&mut origins, url),
            None => log(format_args!("ignoring unusable repository URL {raw}")),
        }
    }

    if let Some(raw) = mirrorlist {
        match fetch_mirrors(fetcher, raw).await {
            Ok(mirrors) if !mirrors.is_empty() => {
                for mirror in mirrors {
                    push_unique(&mut origins, mirror);
                }
            }
            Ok(_) => {
                log(format_args!("mirrorlist {raw} contained no usable mirrors"));
            }
            Err(err) if origins.is_empty() => return Err(err),
            Err(err) => {
                log(format_args!(
                    "mirrorlist {raw} failed, using configured URLs: {err}"
                ));
            }
        }
    }

    if origins.is_empty() {
        Err(FetchError::NoUrl)
    } else {
        Ok(origins)
    }
}

/// Fetch and parse a mirrorlist or metalink URL into ordered mirror origins.
pub(crate) async fn fetch_mirrors(
    fetcher: &Fetcher,
    raw_url: &str,
) -> Result<Vec<Url>, FetchError> {
    let url = parse_http_url(raw_url).ok_or(FetchError::Unsupported(
        "mirrorlist URL scheme or parameters",
    ))?;
    let data = fetcher.bytes(&url, MIRRORLIST_LIMIT).await?;
    let text = std::str::from_utf8(&data)
        .map_err(|_| FetchError::Invalid("mirrorlist is not valid UTF-8".into()))?;
    parse(text)
}

/// Parse a mirrorlist body: metalink XML, JSON array or one URL per line.
pub(crate) fn parse(content: &str) -> Result<Vec<Url>, FetchError> {
    let trimmed = content.trim_start();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    match trimmed.as_bytes()[0] {
        b'<' => parse_metalink(content),
        b'[' => parse_json(content),
        _ => Ok(parse_text(content)),
    }
}

fn parse_metalink(content: &str) -> Result<Vec<Url>, FetchError> {
    let metalink = Metalink::parse(content).map_err(|err| FetchError::Invalid(err.to_string()))?;
    let mut urls = Vec::new();
    for mirror in metalink.first_file_mirrors_by_priority() {
        if let Some(url) = parse_mirror_origin(&mirror.url) {
            push_unique(&mut urls, url);
        } else {
            log(format_args!(
                "ignoring unusable metalink mirror URL {}",
                mirror.url
            ));
        }
    }
    Ok(urls)
}

fn parse_text(content: &str) -> Vec<Url> {
    let mut urls = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(url) = parse_mirror_origin(line) {
            push_unique(&mut urls, url);
        } else {
            log(format_args!("ignoring unusable mirrorlist URL {line}"));
        }
    }
    urls
}

fn parse_json(content: &str) -> Result<Vec<Url>, FetchError> {
    let entries: Vec<serde_json::Value> = serde_json::from_str(content)
        .map_err(|err| FetchError::Invalid(format!("invalid JSON mirrorlist: {err}")))?;
    let mut urls = Vec::new();
    for entry in entries {
        let Some(raw) = entry.get("url").and_then(|value| value.as_str()) else {
            continue;
        };
        if let Some(url) = parse_mirror_origin(raw) {
            push_unique(&mut urls, url);
        } else {
            log(format_args!("ignoring unusable JSON mirrorlist URL {raw}"));
        }
    }
    Ok(urls)
}

/// Append a repository path and an in-repository location to a mirror origin.
pub(crate) fn join_repo_path(base: &Url, repo_path: &str, location: &str) -> Option<Url> {
    let mut segments = Vec::new();
    for segment in repo_path.split('/').chain(location.split('/')) {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." || segment.contains(['?', '#']) {
            return None;
        }
        segments.push(segment);
    }
    if segments.is_empty() {
        return None;
    }
    let url = base.join(&segments.join("/")).ok()?;
    is_plain_http_url(&url).then_some(url)
}

#[cfg(test)]
mod tests {
    use super::super::testing::{serve, settings};
    use super::*;
    use crate::download::runtime;

    #[test]
    fn parses_text_mirrors_in_order_and_rejects_unsafe_urls() {
        let content = "\
# comment

 http://mirror-a.example/repo/
http://mirror-b.example/repo/repodata/repomd.xml
ftp://mirror-c.example/repo/
http://user:pass@mirror-d.example/repo/
http://mirror-e.example/repo/?token=1
javascript:alert(1)
http://mirror-a.example/repo/
";
        let urls = parse(content).unwrap();
        let urls: Vec<&str> = urls.iter().map(Url::as_str).collect();
        assert_eq!(
            urls,
            [
                "http://mirror-a.example/repo/",
                "http://mirror-b.example/repo/"
            ]
        );
    }

    #[test]
    fn parses_metalink_mirrors_in_priority_order_and_strips_repomd_path() {
        let content = r#"<?xml version="1.0" encoding="utf-8"?>
<metalink xmlns="urn:ietf:params:xml:ns:metalink">
  <file name="repomd.xml">
    <url priority="100">http://slow.example/repo/repodata/repomd.xml</url>
    <url priority="2">http://preferred.example/repo/repodata/repomd.xml</url>
    <url priority="50">http://middle.example/repo/repodata/repomd.xml</url>
    <url>http://plain.example/repo/</url>
  </file>
</metalink>"#;
        let urls = parse(content).unwrap();
        let urls: Vec<&str> = urls.iter().map(Url::as_str).collect();
        assert_eq!(
            urls,
            [
                "http://preferred.example/repo/",
                "http://middle.example/repo/",
                "http://slow.example/repo/",
                "http://plain.example/repo/",
            ]
        );
    }

    #[test]
    fn parses_json_mirrorlist_and_ignores_invalid_entries() {
        let content = r#"[{"url":"http://a.example/repo/"},{"url":123},{"url":"file:///etc/passwd"},{"url":"http://b.example/repo/repodata/repomd.xml"}]"#;
        let urls = parse(content).unwrap();
        let urls: Vec<&str> = urls.iter().map(Url::as_str).collect();
        assert_eq!(urls, ["http://a.example/repo/", "http://b.example/repo/"]);
    }

    #[test]
    fn fetches_mirrorlist_over_http_and_bounds_its_size() {
        let content = r#"<?xml version="1.0"?>
<metalink xmlns="urn:ietf:params:xml:ns:metalink">
  <file name="repomd.xml"><url priority="1">http://mirror.example/repo/repodata/repomd.xml</url></file>
</metalink>"#;
        let (base, requests) = serve(vec![
            ("/list.metalink", 200, content.as_bytes().to_vec()),
            ("/huge", 200, vec![b'a'; MIRRORLIST_LIMIT + 1]),
        ]);
        let runtime = runtime().unwrap();
        let (mirrors, too_large) = runtime.block_on(async {
            let fetcher = Fetcher::new(settings()).unwrap();
            let list = base.join("list.metalink").unwrap();
            let mirrors = fetch_mirrors(&fetcher, list.as_str()).await.unwrap();
            let huge = base.join("huge").unwrap();
            let too_large = fetch_mirrors(&fetcher, huge.as_str()).await.unwrap_err();
            (mirrors, too_large)
        });
        assert_eq!(
            mirrors.iter().map(Url::as_str).collect::<Vec<_>>(),
            ["http://mirror.example/repo/"]
        );
        assert!(matches!(too_large, FetchError::TooLarge));
        assert_eq!(*requests.lock().unwrap(), ["/list.metalink", "/huge"]);
    }

    #[test]
    fn joins_repository_path_and_package_location_safely() {
        let base = Url::parse("http://mirror.example/repo/").unwrap();
        assert_eq!(
            join_repo_path(&base, "/sub/", "x86_64/pkg.rpm")
                .unwrap()
                .as_str(),
            "http://mirror.example/repo/sub/x86_64/pkg.rpm"
        );
        assert!(join_repo_path(&base, "", "../pkg.rpm").is_none());
        assert!(join_repo_path(&base, "", "a?b").is_none());
    }
}

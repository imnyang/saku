use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::backend::Repo;
use crate::download::{Fetcher, Settings, runtime};
use crate::error::{Error, Result};

/// zypper/libzypp default priority.
pub const DEFAULT_PRIORITY: i32 = 99;

/// Loads zypper-style `.repo` files from `dir`.
///
/// `Ok(None)` means the directory does not exist (fresh system or test
/// sandbox). An existing but empty directory returns `Ok(Some(vec![]))`.
///
/// This is a deliberately small INI reader. The real backend will use
/// libzypp's RepoManager; this exists so the mock backend can show the same
/// repository list that zypper uses, without inventing a new config format.
pub fn load_dir(dir: &Path) -> Result<Option<Vec<Repo>>> {
    if !dir.is_dir() {
        return Ok(None);
    }

    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("repo") {
            paths.push(path);
        }
    }
    paths.sort();

    let mut repos: Vec<Repo> = Vec::new();
    for path in paths {
        let content = fs::read_to_string(&path)?;
        for repo in parse(&content) {
            if repos.iter().any(|existing| existing.alias == repo.alias) {
                continue;
            }
            repos.push(repo);
        }
    }

    repos.sort_by(|a, b| a.alias.cmp(&b.alias));
    Ok(Some(repos))
}

/// Loads repositories from a `.repo` file URL or local path.
///
/// Returns `Ok(None)` when `source` is not a `.repo` file reference, so the
/// caller can treat it as a regular repository base URL.
pub fn load_source(source: &str) -> Result<Option<Vec<Repo>>> {
    let trimmed = source.trim();
    let without_suffix = trimmed
        .split(['?', '#'])
        .next()
        .unwrap_or(trimmed)
        .trim_end_matches('/');
    if !without_suffix.ends_with(".repo") {
        return Ok(None);
    }

    let content = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        fetch(trimmed)?
    } else if let Some(path) = trimmed.strip_prefix("file://") {
        fs::read_to_string(path)?
    } else {
        fs::read_to_string(trimmed)?
    };

    let repos = parse(&content);
    if repos.is_empty() {
        return Err(Error::InvalidArgs(format!(
            "no repositories found in .repo file: {source}"
        )));
    }
    Ok(Some(repos))
}

/// Expands libzypp's built-in repository variables in repository URLs.
///
/// Only fields libzypp treats as variables (base URLs and GPG key URLs) are
/// expanded. The mock backend uses this to mirror libzypp's `$releasever`
/// resolution when `--releasever` is given.
pub fn expand_repo_variables(repos: &mut [Repo], releasever: &str) {
    let mut vars = HashMap::new();
    vars.insert("releasever".to_string(), releasever.to_string());
    let (major, minor) = releasever.split_once('.').unwrap_or((releasever, ""));
    vars.insert("releasever_major".to_string(), major.to_string());
    vars.insert("releasever_minor".to_string(), minor.to_string());
    for repo in repos {
        repo.url = expand_variables(&repo.url, &vars);
        if let Some(gpgkey) = &mut repo.gpgkey {
            *gpgkey = expand_variables(gpgkey, &vars);
        }
    }
}

fn expand_variables(input: &str, vars: &HashMap<String, String>) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '$' || index + 1 >= chars.len() {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        if chars[index + 1] == '{' {
            let start = index + 2;
            let Some(relative_end) = chars[start..].iter().position(|ch| *ch == '}') else {
                out.push(chars[index]);
                index += 1;
                continue;
            };
            let end = start + relative_end;
            let inner: String = chars[start..end].iter().collect();
            if let Some((name, default)) = inner.split_once(":-") {
                let value = vars
                    .get(name)
                    .filter(|value| !value.is_empty())
                    .cloned()
                    .unwrap_or_else(|| expand_variables(default, vars));
                out.push_str(&value);
                index = end + 1;
                continue;
            }
            if let Some((name, alternate)) = inner.split_once(":+") {
                let value = if vars.get(name).is_some_and(|value| !value.is_empty()) {
                    expand_variables(alternate, vars)
                } else {
                    String::new()
                };
                out.push_str(&value);
                index = end + 1;
                continue;
            }
            if let Some(value) = vars.get(&inner) {
                out.push_str(value);
            } else {
                out.push_str("${");
                out.push_str(&inner);
                out.push('}');
            }
            index = end + 1;
            continue;
        }
        let start = index + 1;
        let mut end = start;
        while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
            end += 1;
        }
        if end == start {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        let name: String = chars[start..end].iter().collect();
        if let Some(value) = vars.get(&name) {
            out.push_str(value);
            index = end;
        } else {
            out.push(chars[index]);
            index += 1;
        }
    }
    out
}

/// Validates a `--plus-repo` URI like zypper's `make_url`: scheme URLs are
/// kept (HTTP(S) URLs are parsed), bare local paths must exist and become
/// `dir:` URLs.
pub fn normalize_repo_uri(uri: &str) -> Result<String> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return Err(Error::InvalidArgs("empty repository URI".into()));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(Error::InvalidArgs(format!("invalid repository URI: {uri}")));
    }
    let scheme = trimmed.find(':').and_then(|end| {
        let scheme = &trimmed[..end];
        (!scheme.is_empty()
            && scheme
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.')))
        .then_some(scheme)
    });
    if let Some(scheme) = scheme {
        if matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
            && reqwest::Url::parse(trimmed).is_err()
        {
            return Err(Error::InvalidArgs(format!("invalid repository URI: {uri}")));
        }
        return Ok(trimmed.to_string());
    }

    let path = PathBuf::from(trimmed);
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()?.join(path)
    };
    if !path.exists() {
        return Err(Error::InvalidArgs(format!(
            "specified local path does not exist or is not accessible: {trimmed}"
        )));
    }
    let path = path.canonicalize().unwrap_or(path);
    Ok(format!("dir:{}", path.display()))
}

/// Upper bound for a downloaded `.repo` file.
const MAX_REPO_FILE: usize = 16 * 1024 * 1024;

fn fetch(url: &str) -> Result<String> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|err| Error::InvalidArgs(format!("invalid .repo URL {url}: {err}")))?;
    let runtime = runtime()?;
    let data = runtime.block_on(async {
        let fetcher = Fetcher::new(Settings {
            max_connections: 1,
            ..Settings::default()
        })
        .map_err(|err| Error::Backend(format!("cannot initialize downloader: {err}")))?;
        fetcher
            .bytes(&parsed, MAX_REPO_FILE)
            .await
            .map_err(|err| Error::Zypp(format!("failed to download .repo file {url}: {err}")))
    })?;
    Ok(String::from_utf8_lossy(&data).into_owned())
}

pub fn parse(content: &str) -> Vec<Repo> {
    let mut repos = Vec::new();
    let mut builder: Option<RepoBuilder> = None;

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }

        if let Some(alias) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            if let Some(builder) = builder.take() {
                repos.push(builder.build());
            }

            let alias = alias.trim();
            if !alias.is_empty() {
                builder = Some(RepoBuilder::new(alias));
            }
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if let Some(builder) = builder.as_mut() {
            builder.set(key.trim(), value.trim());
        }
    }

    if let Some(builder) = builder {
        repos.push(builder.build());
    }

    repos
}

struct RepoBuilder {
    alias: String,
    name: Option<String>,
    baseurl: Option<String>,
    mirrorlist: Option<String>,
    enabled: bool,
    gpg_check: bool,
    gpgkeys: Vec<String>,
    priority: i32,
    autorefresh: bool,
    keeppackages: bool,
    content_keywords: Vec<String>,
}

impl RepoBuilder {
    fn new(alias: &str) -> Self {
        Self {
            alias: alias.to_string(),
            name: None,
            baseurl: None,
            mirrorlist: None,
            enabled: true,
            gpg_check: true,
            gpgkeys: Vec::new(),
            priority: DEFAULT_PRIORITY,
            autorefresh: false,
            keeppackages: false,
            content_keywords: Vec::new(),
        }
    }

    fn set(&mut self, key: &str, value: &str) {
        match key.to_ascii_lowercase().as_str() {
            "name" => self.name = Some(value.to_string()),
            "baseurl" => self.baseurl = Some(value.to_string()),
            "mirrorlist" => self.mirrorlist = Some(value.to_string()),
            "enabled" => self.enabled = parse_bool(value, true),
            "gpgcheck" => self.gpg_check = parse_bool(value, true),
            "gpgkey" => {
                for key in value.split_whitespace() {
                    self.gpgkeys.push(key.to_string());
                }
            }
            "autorefresh" => self.autorefresh = parse_bool(value, false),
            "keeppackages" => self.keeppackages = parse_bool(value, false),
            "priority" => self.priority = parse_priority(value),
            "content" | "keywords" => {
                self.content_keywords = value
                    .split(|ch: char| ch.is_whitespace() || ch == ',')
                    .filter(|word| !word.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            _ => {}
        }
    }

    fn build(self) -> Repo {
        Repo {
            name: self.name.unwrap_or_else(|| self.alias.clone()),
            alias: self.alias,
            url: self.baseurl.or(self.mirrorlist).unwrap_or_default(),
            enabled: self.enabled,
            gpg_check: self.gpg_check,
            gpgkey: (!self.gpgkeys.is_empty()).then(|| self.gpgkeys.join(" ")),
            priority: self.priority,
            autorefresh: self.autorefresh,
            keeppackages: self.keeppackages,
            service: None,
            content_keywords: self.content_keywords,
        }
    }
}

fn parse_bool(value: &str, default: bool) -> bool {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}

/// zypper priority semantics (`man zypper`): 1 is the highest priority and
/// 2147483647 the lowest; 0 resets to the default. Values beyond the range
/// keep their intent (`0`/negative/nonsense -> default, too-large -> lowest),
/// matching the silent tolerance of the rest of this parser.
pub fn parse_priority(value: &str) -> i32 {
    match value.trim().parse::<i64>() {
        Ok(priority) if priority > i32::MAX as i64 => i32::MAX,
        Ok(priority) if priority >= 1 => priority as i32,
        _ => DEFAULT_PRIORITY,
    }
}

fn sanitize_ini_field(value: &str) -> String {
    value.replace(['\r', '\n'], "")
}

/// Serializes repositories into zypper-style `.repo` text, as written by
/// `zypper lr --export`. Fields saku does not track (`path`, `type`) are
/// omitted; the result round-trips through [`parse`].
pub fn to_ini(repos: &[Repo]) -> String {
    let mut text = String::new();
    for repo in repos {
        text.push_str(&format!("[{}]\n", sanitize_ini_field(&repo.alias)));
        text.push_str(&format!("name = {}\n", sanitize_ini_field(&repo.name)));
        text.push_str(&format!("enabled = {}\n", u8::from(repo.enabled)));
        text.push_str(&format!("autorefresh = {}\n", u8::from(repo.autorefresh)));
        text.push_str(&format!("baseurl = {}\n", sanitize_ini_field(&repo.url)));
        text.push_str(&format!("keeppackages = {}\n", u8::from(repo.keeppackages)));
        text.push_str(&format!("gpgcheck = {}\n", u8::from(repo.gpg_check)));
        if let Some(gpgkey) = &repo.gpgkey {
            text.push_str(&format!("gpgkey = {}\n", sanitize_ini_field(gpgkey)));
        }
        if repo.priority != DEFAULT_PRIORITY {
            text.push_str(&format!("priority = {}\n", repo.priority));
        }
        text.push('\n');
    }
    text
}

/// Normalizes a `repos --export` destination: `.repo` is appended when
/// missing, and an existing file is refused so an export can never silently
/// destroy a previous export or an existing repositories.d file.
pub fn export_path(path: &str) -> Result<std::path::PathBuf> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(Error::Backend("empty export path".into()));
    }

    let mut path = std::path::PathBuf::from(trimmed);
    if path.extension().and_then(|ext| ext.to_str()) != Some("repo") {
        path.set_extension("repo");
    }
    if path.exists() {
        return Err(Error::Backend(format!(
            "refusing to overwrite existing file: {}",
            path.display()
        )));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multiple_sections_and_defaults() {
        let content = r#"
# generated by zypper
[one]
name = One
baseurl = http://one.example/
enabled = 0
gpgcheck = 0
gpgkey = https://one.example/key.asc
autorefresh = 1
keeppackages = 1
priority = 10

[two]
baseurl=http://two.example/
unknown=ignored
"#;

        let repos = parse(content);
        assert_eq!(repos.len(), 2);

        assert_eq!(repos[0].alias, "one");
        assert_eq!(repos[0].name, "One");
        assert_eq!(repos[0].url, "http://one.example/");
        assert!(!repos[0].enabled);
        assert!(!repos[0].gpg_check);
        assert_eq!(
            repos[0].gpgkey.as_deref(),
            Some("https://one.example/key.asc")
        );
        assert!(repos[0].autorefresh);
        assert!(repos[0].keeppackages);
        assert_eq!(repos[0].priority, 10);

        assert_eq!(repos[1].alias, "two");
        assert_eq!(repos[1].name, "two");
        assert!(repos[1].enabled);
        assert!(repos[1].gpg_check);
        assert_eq!(repos[1].gpgkey, None);
        assert!(!repos[1].autorefresh);
        assert!(!repos[1].keeppackages);
        assert_eq!(repos[1].priority, DEFAULT_PRIORITY);
    }

    #[test]
    fn ignores_files_without_sections() {
        assert!(parse("baseurl=http://example/\n").is_empty());
    }

    #[test]
    fn priority_follows_zypper_semantics() {
        assert_eq!(parse_priority("1"), 1);
        assert_eq!(parse_priority(" 2000 "), 2000);
        // 0 resets to the default, like `zypper -p 0`.
        assert_eq!(parse_priority("0"), DEFAULT_PRIORITY);
        // Nonsense and negatives fall back to the default.
        assert_eq!(parse_priority("soon"), DEFAULT_PRIORITY);
        assert_eq!(parse_priority("-5"), DEFAULT_PRIORITY);
        // Beyond the zypper range clamps to the lowest priority.
        assert_eq!(parse_priority("9999999999"), i32::MAX);
        assert_eq!(parse_priority("3000000000"), i32::MAX);
    }

    #[test]
    fn to_ini_round_trips_through_parse() {
        let repos = vec![Repo {
            alias: "oss".into(),
            name: "Main Repository".into(),
            url: "https://download.opensuse.org/repo/oss/".into(),
            enabled: true,
            gpg_check: false,
            gpgkey: Some("https://download.opensuse.org/repo/key.asc".into()),
            priority: DEFAULT_PRIORITY,
            autorefresh: true,
            keeppackages: true,
            service: None,
            content_keywords: Vec::new(),
        }];

        let text = to_ini(&repos);
        let parsed = parse(&text);
        assert_eq!(parsed, repos);
        assert!(text.contains("keeppackages = 1"));
        // Default priority is omitted from the export, like zypper does.
        assert!(!text.contains("priority"));
    }

    #[test]
    fn export_path_appends_repo_suffix_and_refuses_overwrite() {
        let path = export_path("/tmp/opencode/saku-test-export").unwrap();
        assert_eq!(
            path,
            std::path::PathBuf::from("/tmp/opencode/saku-test-export.repo")
        );

        assert!(export_path("").is_err());

        let existing = std::env::temp_dir().join("saku-export-overwrite-test.repo");
        std::fs::write(&existing, b"existing").unwrap();
        assert!(export_path(existing.to_str().unwrap()).is_err());
        std::fs::remove_file(&existing).unwrap();
    }

    #[test]
    fn load_source_ignores_regular_base_urls() {
        assert!(load_source("https://example.test/repo/").unwrap().is_none());
    }

    #[test]
    fn expands_releasever_repo_variables() {
        let mut repos = vec![Repo {
            alias: "vars".into(),
            name: "Raw $releasever".into(),
            url: "http://example.test/$releasever/${releasever_major}.${releasever_minor}".into(),
            enabled: true,
            gpg_check: true,
            gpgkey: Some("http://example.test/key/${releasever:-fallback}".into()),
            priority: DEFAULT_PRIORITY,
            autorefresh: false,
            keeppackages: false,
            service: None,
            content_keywords: Vec::new(),
        }];
        expand_repo_variables(&mut repos, "15.6");
        assert_eq!(repos[0].name, "Raw $releasever");
        assert_eq!(repos[0].url, "http://example.test/15.6/15.6");
        assert_eq!(
            repos[0].gpgkey.as_deref(),
            Some("http://example.test/key/15.6")
        );

        repos[0].url =
            "http://example.test/$releasever/${releasever_major}.${releasever_minor}".into();
        repos[0].gpgkey = Some("http://example.test/key/${releasever:-fallback}".into());
        expand_repo_variables(&mut repos, "");
        assert_eq!(repos[0].url, "http://example.test//.");
        assert_eq!(
            repos[0].gpgkey.as_deref(),
            Some("http://example.test/key/fallback")
        );
    }

    #[test]
    fn normalizes_plus_repo_uris() {
        assert_eq!(
            normalize_repo_uri("https://example.test/repo/").unwrap(),
            "https://example.test/repo/"
        );
        assert!(normalize_repo_uri("").is_err());
        assert!(normalize_repo_uri("http://").is_err());
        assert!(normalize_repo_uri("/definitely/not/here").is_err());

        let dir = tempfile::tempdir().unwrap();
        let uri = normalize_repo_uri(dir.path().to_str().unwrap()).unwrap();
        assert!(uri.starts_with("dir:/"));
    }

    #[test]
    fn downloads_repo_files_with_the_internal_fetcher() {
        let body = b"[remote]\nname = Remote\nbaseurl = https://example.test/repo/\n\
                     enabled = 1\ngpgcheck = 0\n";
        let (base, requests) = crate::download::testing::serve(vec![
            ("/redirect.repo", 302, b"/remote.repo".to_vec()),
            ("/remote.repo", 200, body.to_vec()),
        ]);
        let url = base.join("redirect.repo").unwrap().to_string();

        let repos = load_source(&url).unwrap().expect("a .repo file");
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].alias, "remote");
        assert_eq!(repos[0].name, "Remote");
        assert_eq!(repos[0].url, "https://example.test/repo/");
        assert!(!repos[0].gpg_check);
        assert_eq!(
            *requests.lock().unwrap(),
            ["/redirect.repo", "/remote.repo"]
        );

        let missing = base.join("missing.repo").unwrap().to_string();
        assert!(load_source(&missing).is_err());
    }
}

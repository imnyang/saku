//! Metalink (RFC 5854, `application/metalink4+xml`) parsing.
//!
//! Used by [`crate::download::mirrorlist`] to turn repository metalink files
//! into ordered mirror candidates. Keeping the parser and ranking rules here
//! means saku's download layer and future MirrorCache support share one model.
//!
//! References:
//! - <https://datatracker.ietf.org/doc/html/rfc5854>
//! - Metalink3 (`application/metalink+xml`) is intentionally not handled;
//!   openSUSE mirrors and MirrorCache emit metalink4 documents.

use quick_xml::de::from_str;
use serde::Deserialize;

use crate::error::{Error, Result};

/// A parsed metalink4 document.
#[derive(Debug, Clone)]
pub struct Metalink {
    /// The document origin URL (`<origin>`), when present.
    pub origin: Option<String>,
    /// Publication timestamp of the document (`<published>`).
    pub published: Option<String>,
    /// Files described by the document.
    pub files: Vec<MetalinkFile>,
}

/// One `<file>` entry: a downloadable resource plus its mirrors.
#[derive(Debug, Clone)]
pub struct MetalinkFile {
    pub name: String,
    /// File size in bytes, when the document provides it.
    pub size: Option<u64>,
    /// Mirror URLs, in document order.
    pub mirrors: Vec<Mirror>,
}

/// One mirror URL for a file.
#[derive(Debug, Clone)]
pub struct Mirror {
    pub url: String,
    /// ISO 3166-1 country code hint (`<url location="de">`).
    pub location: Option<String>,
    /// RFC 5854 priority, 1..=999999. Lower wins. (Deprecated by the RFC in
    /// favor of `preference`, but still emitted by openSUSE mirrors.)
    pub priority: Option<u32>,
    /// RFC 5854 preference, 1..=100. Higher wins.
    pub preference: Option<u32>,
}

impl Mirror {
    /// RFC 5854 rank key: priority 1..=999999 with lower numbers first;
    /// mirrors without a priority rank last.
    fn rank(&self) -> u32 {
        self.priority.unwrap_or(u32::MAX)
    }
}

impl Metalink {
    pub fn parse(content: &str) -> Result<Self> {
        let doc: MetalinkDoc =
            from_str(content).map_err(|err| Error::Backend(format!("invalid metalink: {err}")))?;
        Ok(Self {
            origin: doc.origin.and_then(|origin| origin.text),
            published: doc.published,
            files: doc
                .file
                .into_iter()
                .map(|file| MetalinkFile {
                    name: file.name.unwrap_or_default(),
                    size: file.size,
                    mirrors: file
                        .url
                        .into_iter()
                        .map(|url| Mirror {
                            url: url.text.unwrap_or_default(),
                            location: url.location,
                            priority: url.priority.and_then(|value| value.parse().ok()),
                            preference: url.preference,
                        })
                        .collect(),
                })
                .collect(),
        })
    }

    /// Mirrors for a file, best-first. Ties keep document order.
    pub fn mirrors_by_priority(&self, file: &str) -> Vec<&Mirror> {
        let Some(entry) = self.files.iter().find(|entry| entry.name == file) else {
            return Vec::new();
        };
        ranked(entry)
    }

    /// Mirrors of the first `<file>` entry, best-first.
    ///
    /// libzypp's metalink parser ignores files after the first one and uses
    /// its URLs as repository origins; mirroring that keeps saku's metadata
    /// and package origins consistent with libzypp.
    pub fn first_file_mirrors_by_priority(&self) -> Vec<&Mirror> {
        self.files.first().map(ranked).unwrap_or_default()
    }
}

fn ranked(entry: &MetalinkFile) -> Vec<&Mirror> {
    let mut mirrors = entry.mirrors.iter().collect::<Vec<_>>();
    mirrors.sort_by_key(|mirror| mirror.rank());
    mirrors
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct MetalinkDoc {
    origin: Option<Origin>,
    published: Option<String>,
    #[serde(default)]
    file: Vec<FileDoc>,
}

#[derive(Debug, Deserialize)]
struct Origin {
    #[serde(rename = "@dynamic")]
    _dynamic: Option<bool>,
    #[serde(rename = "$text")]
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FileDoc {
    #[serde(rename = "@name")]
    name: Option<String>,
    #[serde(default)]
    url: Vec<UrlDoc>,
    size: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct UrlDoc {
    #[serde(rename = "@location")]
    location: Option<String>,
    #[serde(rename = "@priority")]
    priority: Option<String>,
    #[serde(rename = "@preference")]
    preference: Option<u32>,
    #[serde(rename = "$text")]
    text: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<metalink xmlns="urn:ietf:params:xml:ns:metalink">
  <origin dynamic="false">https://download.opensuse.org/repo/saku.rpm.meta4</origin>
  <published>2026-12-17T00:00:00Z</published>
  <file name="saku.rpm">
    <size>1024</size>
    <url location="de" priority="50">https://mirror-a.example/saku.rpm</url>
    <url location="jp">https://mirror-b.example/saku.rpm</url>
    <url location="us" priority="1">https://mirror-c.example/saku.rpm</url>
    <url preference="100">https://mirror-d.example/saku.rpm</url>
  </file>
</metalink>"#;

    #[test]
    fn parses_origin_published_and_mirrors() {
        let metalink = Metalink::parse(SAMPLE).unwrap();

        assert_eq!(
            metalink.origin.as_deref(),
            Some("https://download.opensuse.org/repo/saku.rpm.meta4")
        );
        assert_eq!(metalink.published.as_deref(), Some("2026-12-17T00:00:00Z"));

        let file = &metalink.files[0];
        assert_eq!(file.name, "saku.rpm");
        assert_eq!(file.size, Some(1024));
        assert_eq!(file.mirrors.len(), 4);
        assert_eq!(file.mirrors[0].url, "https://mirror-a.example/saku.rpm");
        assert_eq!(file.mirrors[0].location.as_deref(), Some("de"));
        assert_eq!(file.mirrors[0].priority, Some(50));
        assert_eq!(file.mirrors[3].priority, None);
        assert_eq!(file.mirrors[3].preference, Some(100));
    }

    #[test]
    fn ranks_priorities_ascending_and_missing_priority_last() {
        let metalink = Metalink::parse(SAMPLE).unwrap();
        let ranked = metalink.mirrors_by_priority("saku.rpm");

        let urls: Vec<&str> = ranked.iter().map(|mirror| mirror.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://mirror-c.example/saku.rpm", // priority 1
                "https://mirror-a.example/saku.rpm", // priority 50
                "https://mirror-b.example/saku.rpm", // no priority, document order
                "https://mirror-d.example/saku.rpm",
            ]
        );
    }

    #[test]
    fn unknown_file_yields_no_mirrors() {
        let metalink = Metalink::parse(SAMPLE).unwrap();
        assert!(metalink.mirrors_by_priority("other.rpm").is_empty());
    }

    #[test]
    fn rejects_invalid_xml() {
        assert!(Metalink::parse("<metalink><file>").is_err());
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;

    #[test]
    fn first_file_mirrors_ignore_later_files() {
        let xml = r#"<?xml version="1.0"?>
<metalink xmlns="urn:ietf:params:xml:ns:metalink">
  <file name="repomd.xml">
    <url priority="2">http://second.example/repomd.xml</url>
    <url priority="1">http://first.example/repomd.xml</url>
  </file>
  <file name="other.xml">
    <url>http://other.example/other.xml</url>
  </file>
</metalink>"#;
        let metalink = Metalink::parse(xml).unwrap();
        let urls: Vec<&str> = metalink
            .first_file_mirrors_by_priority()
            .iter()
            .map(|mirror| mirror.url.as_str())
            .collect();
        assert_eq!(
            urls,
            [
                "http://first.example/repomd.xml",
                "http://second.example/repomd.xml"
            ]
        );
    }
}

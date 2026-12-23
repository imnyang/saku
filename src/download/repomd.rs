//! `repodata/repomd.xml` parsing and the choice of files libzypp will ask for.

use std::collections::BTreeMap;
use std::path::{Component, Path};

use serde::Deserialize;

use super::{Checksum, FetchError};

#[derive(Debug, Deserialize)]
struct Document {
    #[serde(default)]
    tags: Option<Tags>,
    #[serde(default)]
    data: Vec<Data>,
}

#[derive(Debug, Deserialize)]
struct Tags {
    #[serde(default)]
    content: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Data {
    #[serde(rename = "@type")]
    kind: String,
    location: Location,
    checksum: Option<ChecksumElement>,
    size: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct Location {
    #[serde(rename = "@href")]
    href: String,
}

#[derive(Debug, Deserialize)]
struct ChecksumElement {
    #[serde(rename = "@type")]
    kind: String,
    #[serde(rename = "$text")]
    value: String,
}

#[derive(Debug)]
pub struct Repomd {
    pub files: Vec<MetadataFile>,
    /// Additional signing keys announced by the repository (file names).
    pub key_files: Vec<String>,
    /// Every `<tags><content>` value, as libzypp's `RepoInfo::contentKeywords`
    /// reads them from the cached `repomd.xml`.
    pub content_keywords: Vec<String>,
}

#[derive(Debug)]
pub struct MetadataFile {
    /// Path relative to the repository root.
    pub href: String,
    pub checksum: Checksum,
    pub size: Option<u64>,
}

impl Repomd {
    /// Mirrors libzypp's `RepomdFileCollector`: skip SQLite databases, changelogs
    /// and file lists, prefer zchunk, and only take wanted translations. If the
    /// choice ever differs, libzypp finds a file missing from the staged
    /// metadata and the repository is refreshed the regular way.
    pub fn parse(content: &str, locales: &[String]) -> Result<Self, FetchError> {
        let document: Document = quick_xml::de::from_str(content)
            .map_err(|_| FetchError::Unsupported("unreadable repomd.xml"))?;

        let mut wanted: BTreeMap<String, Data> = BTreeMap::new();
        for data in document.data {
            let zchunk = data.kind.ends_with("_zck");
            let base = data.kind.trim_end_matches("_zck").to_string();
            let skip = base.ends_with("_db")
                || (base == "other" && !env_enabled("ZYPP_REPOMD_WITH_OTHER"))
                || (base == "filelists" && !env_enabled("ZYPP_REPOMD_WITH_FILELISTS"))
                || base
                    .strip_prefix("susedata.")
                    .is_some_and(|locale| !locales.iter().any(|wanted| wanted == locale));
            if !skip && (zchunk || !wanted.contains_key(&base)) {
                wanted.insert(base, data);
            }
        }

        let files = wanted
            .into_values()
            .map(|data| {
                if !is_inside_repository(&data.location.href) {
                    return Err(FetchError::Unsupported("metadata outside the repository"));
                }
                let checksum = data
                    .checksum
                    .and_then(|sum| Checksum::new(&sum.kind, &sum.value))
                    .ok_or(FetchError::Unsupported("metadata checksum type"))?;
                Ok(MetadataFile {
                    href: data.location.href,
                    checksum,
                    size: data.size,
                })
            })
            .collect::<Result<_, _>>()?;

        let content_keywords = document
            .tags
            .as_ref()
            .map(|tags| tags.content.clone())
            .unwrap_or_default();
        let key_files = document
            .tags
            .map(|tags| tags.content)
            .unwrap_or_default()
            .iter()
            .filter(|tag| tag.starts_with("gpg-pubkey"))
            .filter_map(|tag| tag.split('?').next())
            .filter(|file| !file.contains('/'))
            .map(str::to_string)
            .collect();

        Ok(Self {
            files,
            key_files,
            content_keywords,
        })
    }
}

fn is_inside_repository(href: &str) -> bool {
    !href.is_empty()
        && !href.contains(['?', '#', '%', ':'])
        && Path::new(href)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn env_enabled(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "1" | "yes" | "true" | "on" | "always"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(kind: &str, href: &str) -> String {
        format!(
            r#"<data type="{kind}"><checksum type="sha256">{}</checksum>
               <open-checksum type="sha256">{}</open-checksum>
               <location href="{href}"/><timestamp>1</timestamp><size>7</size></data>"#,
            "ab".repeat(32),
            "cd".repeat(32),
        )
    }

    fn document(entries: &[String]) -> String {
        format!(
            r#"<?xml version="1.0"?>
            <repomd xmlns="http://linux.duke.edu/metadata/repo"
                    xmlns:rpm="http://linux.duke.edu/metadata/rpm">
            <revision>1</revision>
            <tags><content>pool</content><content>gpg-pubkey-29b700a4-1.asc?fpr=AD48</content>
            <repo>obsproduct://x</repo></tags>{}</repomd>"#,
            entries.concat()
        )
    }

    #[test]
    fn selects_what_libzypp_selects() {
        let xml = document(&[
            data("primary", "repodata/p.xml.gz"),
            data("primary_zck", "repodata/p.xml.zck"),
            data("primary_db", "repodata/p.sqlite"),
            data("filelists", "repodata/f.xml.gz"),
            data("other", "repodata/o.xml.gz"),
            data("susedata.ko", "repodata/ko.xml.gz"),
            data("susedata.de", "repodata/de.xml.gz"),
            data("updateinfo", "repodata/u.xml.gz"),
        ]);
        let repomd = Repomd::parse(&xml, &["ko".into()]).unwrap();

        let hrefs: Vec<&str> = repomd.files.iter().map(|file| file.href.as_str()).collect();
        assert_eq!(
            hrefs,
            [
                "repodata/p.xml.zck",
                "repodata/ko.xml.gz",
                "repodata/u.xml.gz"
            ]
        );
        assert_eq!(repomd.files[0].size, Some(7));
        assert_eq!(repomd.key_files, ["gpg-pubkey-29b700a4-1.asc"]);
        assert_eq!(
            repomd.content_keywords,
            ["pool", "gpg-pubkey-29b700a4-1.asc?fpr=AD48"]
        );
    }

    #[test]
    fn rejects_locations_outside_the_repository() {
        for href in [
            "../../etc/passwd",
            "/etc/passwd",
            "a/../../b",
            "http://x/y",
            "",
        ] {
            let xml = document(&[data("primary", href)]);
            assert!(Repomd::parse(&xml, &[]).is_err(), "{href}");
        }
    }
}

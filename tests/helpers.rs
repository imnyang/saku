//! Backend-independent tests for library utility helpers.

use std::cmp::Ordering;

use saku::backend::{read_requested_locales, write_requested_locales};
use saku::version::compare;

#[test]
fn versioncmp_handles_rpm_epoch_tilde_caret_and_numeric_rules() {
    // Epochs default to zero and ignore leading zeroes.
    assert_eq!(compare("0:1.0", "1.0", false), Ordering::Equal);
    assert_eq!(compare("01:1.0", "1:1.0", false), Ordering::Equal);
    assert_eq!(compare("2:1.0", "1:9.9", false), Ordering::Greater);

    // A missing release only matches any release when requested; otherwise
    // it sorts before an explicit release.
    assert_eq!(compare("1.0", "1.0-5", true), Ordering::Equal);
    assert_eq!(compare("1.0", "1.0-5", false), Ordering::Less);
    assert_eq!(compare("1.0-1", "1.0-1", true), Ordering::Equal);
    assert_eq!(compare("1.0-2", "1.0-10", false), Ordering::Less);

    // Tilde sorts before the base version, and repeated tildes sort earlier.
    assert_eq!(compare("1.0~~", "1.0~", false), Ordering::Less);
    assert_eq!(compare("1.0~rc1", "1.0~rc2", false), Ordering::Less);
    assert_eq!(compare("1.0~rc1", "1.0", false), Ordering::Less);

    // Caret sorts after the base version but before the next version segment;
    // it is newer than a tilde prerelease too.
    assert_eq!(compare("1.0^", "1.0", false), Ordering::Greater);
    assert_eq!(compare("1.0^git1", "1.0~rc1", false), Ordering::Greater);
    assert_eq!(compare("1.0^git1", "1.0^git2", false), Ordering::Less);
    assert_eq!(compare("1.0^git1", "1.0.1", false), Ordering::Less);

    // Numeric segments compare numerically after trimming leading zeroes;
    // alphabetic segments sort before numeric ones.
    assert_eq!(compare("1.0002", "1.2", false), Ordering::Equal);
    assert_eq!(compare("1.0.0", "1.0", false), Ordering::Greater);
    assert_eq!(compare("1.0a", "1.0.1", false), Ordering::Less);
    assert_eq!(compare("1.0..0", "1.0__0", false), Ordering::Equal);

    // Empty versions are ordered below non-empty ones.
    assert_eq!(compare("", "", false), Ordering::Equal);
    assert_eq!(compare("", "1", false), Ordering::Less);
}

#[test]
fn requested_locale_helpers_normalize_and_write_sorted_unique_entries() {
    let root = tempfile::tempdir().unwrap();

    // Missing file means no requested locales.
    assert!(read_requested_locales(root.path()).unwrap().is_empty());

    // Writes sort and deduplicate, creating parent directories as needed.
    let root = root.path().join("nested/root");
    write_requested_locales(&root, &["fr".into(), "de".into(), "fr".into()]).unwrap();
    let content = std::fs::read_to_string(root.join("var/lib/zypp/RequestedLocales")).unwrap();
    assert_eq!(content, "de\nfr\n");
    assert_eq!(read_requested_locales(&root).unwrap(), ["de", "fr"]);

    // Reads strip comments, whitespace, blank lines and duplicates.
    std::fs::write(
        root.join("var/lib/zypp/RequestedLocales"),
        "# leading comment\n  de  \nfr # trailing\n\nde\n  \n",
    )
    .unwrap();
    assert_eq!(read_requested_locales(&root).unwrap(), ["de", "fr"]);

    // Writing an empty list clears the requested locales.
    write_requested_locales(&root, &[]).unwrap();
    let content = std::fs::read_to_string(root.join("var/lib/zypp/RequestedLocales")).unwrap();
    assert!(content.is_empty());
    assert!(read_requested_locales(&root).unwrap().is_empty());
}

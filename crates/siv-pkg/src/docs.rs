use std::path::Path;

/// The local filename of a ruleset-relative guide, excluding fragments and queries.
/// Classify references the same way on every host, including Windows paths.
/// Never attempt to fetch or resolve a URI during certification.
pub fn package_doc_path(reference: &str) -> Option<&Path> {
    let filename = reference.split(['#', '?']).next()?;
    if filename.is_empty() || filename.starts_with(['/', '\\']) {
        return None;
    }
    // RFC 3986 scheme, including mailto: and urn: without a double slash.
    // This also excludes Windows drive prefixes on non-Windows hosts.
    if let Some((scheme, _)) = filename.split_once(':')
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
    {
        return None;
    }
    Some(Path::new(filename))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_relative_to_the_package_have_a_guide_path() {
        for reference in [
            "",
            "#intro",
            "?view=full",
            "/opt/guide.md",
            "//host/doc",
            r"\\host\guide",
            r"\guide",
            r"C:\guide.md",
            "file:///guide.md",
            "https://host/doc",
            "mailto:team@example.org",
            "urn:policy:fix",
            "git+ssh://host/guide",
        ] {
            assert_eq!(package_doc_path(reference), None, "{reference}");
        }
        for (reference, filename) in [
            ("docs/fix.md", "docs/fix.md"),
            ("./docs/fix.md#intro", "./docs/fix.md"),
            ("../readme.md?show=src#top", "../readme.md"),
            ("docs/foo:bar", "docs/foo:bar"),
        ] {
            assert_eq!(
                package_doc_path(reference),
                Some(Path::new(filename)),
                "{reference}"
            );
        }
    }
}

//! Container image references: `[registry[:port]/]repo[:tag][@digest]`.

/// The parts of an image reference that policy rules care about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub tag: Option<String>,
    pub digest: Option<String>,
}

fn is_valid_digest(d: &str) -> bool {
    let Some((algo, hex)) = d.split_once(':') else {
        return false;
    };
    !algo.is_empty()
        && algo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !hex.is_empty()
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

impl ImageRef {
    pub fn parse(image: &str) -> ImageRef {
        let (name, digest) = match image.split_once('@') {
            Some((n, d)) if is_valid_digest(d) => (n, Some(d.to_string())),
            Some((n, _)) => (n, None),
            None => (image, None),
        };
        // A `:` only starts a tag after the last `/`; before it, it is a registry port.
        let last_segment = name.rsplit('/').next().unwrap_or(name);
        let tag = match last_segment.rsplit_once(':') {
            Some((_, t)) if !t.is_empty() => Some(t.to_string()),
            _ => None,
        };
        ImageRef { tag, digest }
    }

    /// Pinned by content digest (`@sha256:...`).
    pub fn pinned(&self) -> bool {
        self.digest.is_some()
    }

    /// Kubernetes resolves it to a moving target: no digest and the tag is `latest` or missing
    /// (a missing tag means `latest`).
    pub fn is_latest(&self) -> bool {
        self.digest.is_none() && self.tag.as_deref().is_none_or(|t| t == "latest")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> (Option<String>, Option<String>, bool, bool) {
        let r = ImageRef::parse(s);
        (r.tag.clone(), r.digest.clone(), r.pinned(), r.is_latest())
    }

    #[test]
    fn tags_digests_registries_and_ports() {
        assert_eq!(p("nginx"), (None, None, false, true));
        assert_eq!(
            p("nginx:latest"),
            (Some("latest".into()), None, false, true)
        );
        assert_eq!(
            p("nginx:1.25.3"),
            (Some("1.25.3".into()), None, false, false)
        );
        assert_eq!(
            p("localhost:5000/team/app"),
            (None, None, false, true),
            "a registry port is not a tag"
        );
        assert_eq!(
            p("registry.example.com:5000/team/app:v2"),
            (Some("v2".into()), None, false, false)
        );
        assert_eq!(
            p("app@sha256:abc"),
            (None, Some("sha256:abc".into()), true, false)
        );
        assert_eq!(
            p("app:latest@sha256:abc"),
            (
                Some("latest".into()),
                Some("sha256:abc".into()),
                true,
                false
            ),
            "a digest pins even a latest tag"
        );
        assert_eq!(p("app:"), (None, None, false, true));
    }

    #[test]
    fn invalid_digests_do_not_pin() {
        for image in [
            "nginx@foo",
            "nginx@",
            "nginx@sha256:",
            "nginx@:abc",
            "nginx@sha256:xyz",
            "nginx@sha256:abc:def",
            "nginx@sha256:abc@extra",
        ] {
            assert_eq!(p(image), (None, None, false, true), "{image}");
        }
        assert_eq!(
            p("nginx:1.25@foo"),
            (Some("1.25".into()), None, false, false)
        );
        assert_eq!(
            p("app@sha_256-1:0a9F"),
            (None, Some("sha_256-1:0a9F".into()), true, false)
        );
    }
}

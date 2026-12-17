//! Update discovery for the dandibbert/openless fork.
//!
//! GitHub Releases are canonical. A nearby GitHub mirror may accelerate downloads,
//! but this fork does not publish to the upstream CDN. Tauri still verifies the
//! signed artifact and version before installation. The initial switch away from
//! the inherited upstream key requires a manual installation.

use crate::types::UpdateChannel;
#[path = "update_source/artifact_fallback.rs"]
mod artifact_fallback;
#[path = "update_source/signature_index.rs"]
mod signature_index;
pub(crate) use artifact_fallback::{
    github_fallback_for_cdn_artifact, resolve_artifact_download_url,
};

pub const DIRECT_BASE: &str = "https://github.com/dandibbert/openless";
pub const MIRROR_BASE: &str = "https://fastgit.cc/https://github.com/dandibbert/openless";

pub fn stable_endpoint_templates() -> Vec<String> {
    vec![
        format!("{MIRROR_BASE}/releases/latest/download/latest-{{{{target}}}}-{{{{arch}}}}-mirror.json"),
        format!("{DIRECT_BASE}/releases/latest/download/latest-{{{{target}}}}-{{{{arch}}}}.json"),
    ]
}

pub fn beta_endpoint_templates(tag: &str) -> Vec<String> {
    vec![
        format!("{MIRROR_BASE}/releases/download/{tag}/latest-{{{{target}}}}-{{{{arch}}}}-beta-mirror.json"),
        format!("{DIRECT_BASE}/releases/download/{tag}/latest-{{{{target}}}}-{{{{arch}}}}-beta.json"),
    ]
}

/// Full manifest URLs for Android. The caller must discover the latest Beta
/// tag first; there is no globally rolling Beta manifest in GitHub Releases.
pub fn manifest_urls(
    channel: UpdateChannel,
    target: &str,
    arch: &str,
    beta_tag: Option<&str>,
) -> Vec<String> {
    let templates = match channel {
        UpdateChannel::Stable => stable_endpoint_templates(),
        UpdateChannel::Beta => beta_endpoint_templates(
            beta_tag.expect("Beta requires an explicitly resolved prerelease tag"),
        ),
    };
    templates
        .into_iter()
        .map(|template| {
            template
                .replace("{{target}}", target)
                .replace("{{arch}}", arch)
        })
        .collect()
}

/// Rolling GitHub-latest JSON used as Android's secondary source. `/releases/latest`
/// does not include prereleases, so Beta typically falls through to tag discovery.
pub fn manifest_url(channel: UpdateChannel, target: &str, arch: &str) -> String {
    let name = match channel {
        UpdateChannel::Stable => format!("latest-{target}-{arch}-mirror.json"),
        UpdateChannel::Beta => format!("latest-{target}-{arch}-beta-mirror.json"),
    };
    format!("{MIRROR_BASE}/releases/latest/download/{name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_manifest_is_scoped_to_fork_release() {
        let urls = manifest_urls(UpdateChannel::Stable, "darwin", "aarch64", None);
        assert_eq!(urls.len(), 2);
        assert!(urls[0].contains("/dandibbert/openless/releases/latest/download/"));
        assert!(urls[0].ends_with("latest-darwin-aarch64-mirror.json"));
        assert!(urls[1].ends_with("latest-darwin-aarch64.json"));
        assert!(!urls[1].contains("-beta"));
    }

    #[test]
    fn beta_manifest_uses_tag_and_beta_suffix() {
        let urls = manifest_urls(UpdateChannel::Beta, "android", "aarch64", Some("v2.0.2-Beta.3-tauri"));
        assert_eq!(urls.len(), 2);
        assert!(urls[0].contains("/releases/download/v2.0.2-Beta.3-tauri/"));
        assert!(urls[0].ends_with("latest-android-aarch64-beta-mirror.json"));
        assert!(urls[1].ends_with("latest-android-aarch64-beta.json"));
    }

    #[test]
    fn all_supported_target_arch_combinations() {
        for (target, arch) in [
            ("darwin", "aarch64"),
            ("darwin", "x86_64"),
            ("windows", "x86_64"),
            ("android", "aarch64"),
            ("android", "armv7"),
            ("android", "i686"),
            ("android", "x86_64"),
        ] {
            let urls = manifest_urls(UpdateChannel::Stable, target, arch, None);
            assert!(urls.iter().all(|url| url.contains("dandibbert/openless")));
            assert!(urls[1].ends_with(&format!("latest-{target}-{arch}.json")));
        }
    }

    #[test]
    fn android_secondary_manifest_stays_on_the_fork_mirror() {
        let stable = manifest_url(UpdateChannel::Stable, "android", "aarch64");
        assert!(stable.contains("dandibbert/openless"));
        assert!(stable.ends_with("latest-android-aarch64-mirror.json"));
        assert!(!stable.contains("aeoform"));
        let beta = manifest_url(UpdateChannel::Beta, "android", "aarch64");
        assert!(beta.ends_with("latest-android-aarch64-beta-mirror.json"));
    }
}

fn github_feed_tag(feed: &str, channel: UpdateChannel) -> Option<&str> {
    github_feed_tags(feed, channel).into_iter().next()
}

fn github_feed_tags(feed: &str, channel: UpdateChannel) -> Vec<&str> {
    let mut tags: Vec<_> = feed
        .split("<entry>")
        .skip(1)
        .filter_map(|entry| {
            let entry = entry.split("</entry>").next()?;
            let tag = entry
                .split("href=\"https://github.com/dandibbert/openless/releases/tag/")
                .nth(1)?
                .split('"')
                .next()?;
            let version = semver::Version::parse(
                tag.strip_prefix('v')
                    .unwrap_or(tag)
                    .strip_suffix("-tauri")?,
            )
            .ok()?;
            let matches = match channel {
                UpdateChannel::Stable => version.pre.is_empty(),
                UpdateChannel::Beta => version
                    .pre
                    .as_str()
                    .to_ascii_lowercase()
                    .starts_with("beta."),
            };
            matches.then_some((version, tag))
        })
        .collect();
    tags.sort_by(|a, b| b.0.cmp_precedence(&a.0));
    tags.dedup_by(|a, b| a.1 == b.1);
    tags.into_iter().map(|(_, tag)| tag).collect()
}

#[path = "update_source/android.rs"]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
mod android;
#[allow(unused_imports)]
pub(crate) use android::*;

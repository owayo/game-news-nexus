//! Game News Nexus の配布版を GitHub Releases で確認する。

use anyhow::{Context as _, Result, ensure};
use gnn_core::source::{APP_VERSION, compare_versions};
use serde::Deserialize;

use crate::http::{HttpFetcher, NetworkPolicy, read_capped};

const API_URL: &str = "https://api.github.com/repos/owayo/game-news-nexus/releases/latest";
pub const RELEASE_PAGE: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/latest");

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

/// latest は公開済みの正式版を返す。実行中の版より新しければ、その版を返す。
pub async fn available_version(http: &HttpFetcher) -> Result<Option<String>> {
    let response = http
        .client(NetworkPolicy::Any)
        .get(API_URL)
        .header(
            reqwest::header::USER_AGENT,
            concat!("Game-News-Nexus/", env!("CARGO_PKG_VERSION")),
        )
        .send()
        .await
        .context("GitHub に接続できません")?
        .error_for_status()
        .context("公開されている版を取得できません")?;
    let bytes = read_capped(response, 1024 * 1024).await?;
    let release: Release = serde_json::from_slice(&bytes).context("リリース情報を読めません")?;
    newer_version(&release.tag_name, APP_VERSION)
}

fn newer_version(tag: &str, current: &str) -> Result<Option<String>> {
    let version = tag
        .strip_prefix('v')
        .context("リリースタグに v がありません")?;
    let mut parts = version.split('.');
    ensure!(
        parts.clone().count() == 3 && parts.all(|part|
            part.bytes().all(|b| b.is_ascii_digit()) && part.parse::<u64>().is_ok()
        ),
        "リリースタグの版番号が正しくありません"
    );
    Ok(compare_versions(version, current)
        .is_gt()
        .then(|| version.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_published_versions_numerically() {
        let current = "26.9.999";
        for newer in ["26.9.1000", "26.10.100", "27.1.100"] {
            assert_eq!(
                newer_version(&format!("v{newer}"), current)
                    .unwrap()
                    .as_deref(),
                Some(newer)
            );
        }
        for old in ["v26.9.999", "v26.9.100", "v25.12.100"] {
            assert_eq!(newer_version(old, current).unwrap(), None);
        }
        for invalid in [
            "26.10.100",
            "v27.1",
            "v27..100",
            "v27.1.100.1",
            "v27.1.100-rc.1",
            "v27.1.+100",
        ] {
            assert!(newer_version(invalid, current).is_err(), "{invalid}");
        }
    }
}

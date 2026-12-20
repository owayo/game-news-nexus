//! 新着をゲームごとにまとめ、一覧と同じアイコンを添えて OS に渡す。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gnn_core::SourceConfig;
use gnn_fetch::ImageCache;
use gpui_kit::{App, AsyncApp, SystemNotification};

use crate::icons;
use crate::services::AddedEntry;
use crate::state::AppState;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[derive(Clone)]
struct GameNotice {
    source_id: String,
    icon: Option<String>,
    message: SystemNotification,
}

pub(super) fn notify_new_entries(added: &[AddedEntry], cx: &mut App) {
    let app = AppState::global(cx);
    let state = app.read(cx);
    if !state.settings().notify_new_entries || added.is_empty() {
        return;
    }
    let images = state.services().images().clone();
    let dir = state
        .services()
        .paths()
        .cache_dir()
        .join("notification-icons");
    let notices = by_game(added, state.enabled_sources());
    let prepared = cx.background_executor().spawn(async move {
        // Windows は通知センターからも PNG を読むので、表示の直後には消さない。
        let _ = icons::prune_older_than(&dir, &[], Duration::from_secs(7 * 24 * 60 * 60));
        notices
            .into_iter()
            .map(|notice| {
                let path = notice.prepare_icon(&images, &dir);
                (notice, path)
            })
            .collect::<Vec<_>>()
    });

    cx.spawn(async move |cx| {
        let prepared = prepared.await;
        #[cfg(target_os = "macos")]
        if prepared.iter().any(|(_, path)| path.is_some())
            && !cx.background_executor().spawn(macos::authorized()).await
        {
            return;
        }
        for (notice, path) in prepared {
            if let Some(path) = path {
                if !cx.update(|cx| notice.enabled(cx)) {
                    continue;
                }
                match show_with_icon(&notice, &path, cx).await {
                    Ok(()) => continue,
                    Err(err) => tracing::warn!(
                        source = notice.source_id,
                        "画像付きの通知を出せません: {err:#}"
                    ),
                }
            }
            cx.update(|cx| notice.show_text(cx));
        }
    })
    .detach();
}

impl GameNotice {
    fn prepare_icon(&self, images: &ImageCache, dir: &Path) -> Option<PathBuf> {
        let icon = self.icon.as_deref().filter(|s| !s.trim().is_empty())?;
        icons::notification_icon(images, dir, icon)
            .inspect_err(|err| {
                tracing::debug!(
                    source = self.source_id,
                    "通知のアイコンを作れません: {err:#}"
                );
            })
            .ok()
    }

    /// 画像の準備中や OS の応答待ちに、通知や成人向けの同意が切られた場合にも出さない。
    fn enabled(&self, cx: &App) -> bool {
        let app = AppState::global(cx);
        let state = app.read(cx);
        state.settings().notify_new_entries
            && !state.hides(&self.source_id)
            && state
                .resolved(&self.source_id)
                .is_some_and(|source| source.enabled)
    }

    fn show_text(self, cx: &App) {
        if self.enabled(cx) {
            cx.show_system_notification(self.message);
        }
    }
}

fn by_game<'a>(
    added: &[AddedEntry],
    sources: impl Iterator<Item = &'a SourceConfig>,
) -> Vec<GameNotice> {
    let mut groups = HashMap::new();
    for entry in added {
        groups
            .entry(entry.source_id.as_str())
            .or_insert_with(Vec::new)
            .push(entry);
    }
    sources
        .filter_map(|source| {
            let entries = groups.remove(source.id.as_str())?;
            Some(GameNotice {
                source_id: source.id.clone(),
                icon: source.icon.clone(),
                message: summary(&entries),
            })
        })
        .collect()
}

fn summary(entries: &[&AddedEntry]) -> SystemNotification {
    let first = entries[0];
    let mut title = format!("{} の新着", first.source_name);
    let body = if entries.len() == 1 {
        first.title.clone()
    } else {
        title.push_str(&format!(" {} 件", entries.len()));
        let mut lines: Vec<_> = entries
            .iter()
            .take(3)
            .map(|entry| format!("・{}", entry.title))
            .collect();
        if entries.len() > 3 {
            lines.push(format!("ほか {} 件", entries.len() - 3));
        }
        lines.join("\n")
    };
    SystemNotification {
        tag: format!("gnn/{}/{}", first.channel.as_str(), first.entry_id).into(),
        title: title.into(),
        body: body.into(),
        actions: Vec::new(),
    }
}

async fn show_with_icon(notice: &GameNotice, path: &Path, cx: &mut AsyncApp) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        // COM 呼び出しがウィンドウのメッセージを処理するため、cx.update の外で出す。
        windows::show(notice, path, cx)
    }
    #[cfg(target_os = "macos")]
    {
        let note = notice.message.clone();
        let path = path.to_owned();
        cx.background_executor()
            .spawn(async move { macos::show(&note.tag, &note.title, &note.body, &path).await })
            .await
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = path;
        cx.update(|cx| notice.clone().show_text(cx));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gnn_core::source::{Channel, ListKind};
    use gnn_core::templates;

    fn entry(id: &str, entry_id: i64) -> AddedEntry {
        AddedEntry {
            entry_id,
            source_id: id.into(),
            source_name: format!("ゲーム {id}"),
            channel: Channel::News,
            title: format!("記事 {entry_id}"),
        }
    }

    #[test]
    fn groups_by_source_and_opens_each_games_first_article() {
        let mut a = templates::blank(ListKind::Feed, "a".into());
        a.icon = Some("icons/custom.png".into());
        let mut b = templates::blank(ListKind::Feed, "b".into());
        b.icon = Some("https://example.com/favicon.ico".into());
        let added = [
            entry("a", 7),
            entry("b", 8),
            entry("disabled", 9),
            entry("a", 10),
            entry("a", 11),
            entry("a", 12),
        ];
        let notices = by_game(&added, [a, b].iter());
        assert_eq!(notices.len(), 2);
        let first = &notices[0];
        assert_eq!(first.icon.as_deref(), Some("icons/custom.png"));
        assert_eq!(first.message.title.as_str(), "ゲーム a の新着 4 件");
        assert_eq!(
            first.message.body.as_str(),
            "・記事 7\n・記事 10\n・記事 11\nほか 1 件"
        );
        assert_eq!(first.message.tag.as_str(), "gnn/news/7");
        let second = &notices[1];
        assert_eq!(
            second.icon.as_deref(),
            Some("https://example.com/favicon.ico")
        );
        assert_eq!(second.message.title.as_str(), "ゲーム b の新着");
        assert_eq!(second.message.body.as_str(), "記事 8");
        assert_eq!(second.message.tag.as_str(), "gnn/news/8");
    }

    #[test]
    fn missing_icon_leaves_the_notification_intact() {
        let dir = tempfile::tempdir().unwrap();
        let images = ImageCache::new(dir.path().join("images"));
        for icon in [
            None,
            Some(" ".into()),
            Some("https://example.com/missing.png".into()),
        ] {
            let mut source = templates::blank(ListKind::Feed, "game".into());
            source.icon = icon;
            let notices = by_game(&[entry("game", 1)], [source].iter());
            assert!(notices[0].prepare_icon(&images, dir.path()).is_none());
            assert_eq!(notices[0].message.body.as_str(), "記事 1");
            assert_eq!(notices[0].message.tag.as_str(), "gnn/news/1");
        }
    }
}

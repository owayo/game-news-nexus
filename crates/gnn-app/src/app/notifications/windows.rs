//! Windows のトースト。アプリ名はそのままに、本文の横にゲームの画像を出す。

use std::collections::VecDeque;
use std::path::Path;

use anyhow::{Context as _, Result};
use gpui_kit::{AsyncApp, Global, SystemNotification};
use windows::Data::Xml::Dom::{XmlDocument, XmlElement};
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::core::{Interface as _, h};

use super::GameNotice;
use crate::shortcut::APP_ID;

/// 通知センターでのクリックを受け取れるよう、直近のトーストを保持する。
#[derive(Default)]
struct RecentToasts(VecDeque<ToastNotification>);

impl Global for RecentToasts {}

pub(super) fn show(notice: &GameNotice, path: &Path, cx: &AsyncApp) -> Result<()> {
    let document = toast_document(&notice.message, path)?;
    let toast = ToastNotification::CreateToastNotification(&document)?;
    toast.SetTag(&notice.message.tag.as_str().into())?;
    let (activated, response) = flume::bounded(1);
    let failed = activated.clone();
    toast.Activated(&TypedEventHandler::new(move |_, _| {
        let _ = activated.try_send(true);
        Ok(())
    }))?;
    toast.Failed(&TypedEventHandler::new(move |_, _| {
        let _ = failed.try_send(false);
        Ok(())
    }))?;
    ToastNotificationManager::CreateToastNotifierWithId(&APP_ID.into())?.Show(&toast)?;

    cx.update(|cx| {
        let recent = &mut cx.default_global::<RecentToasts>().0;
        recent.push_back(toast);
        if recent.len() > 64 {
            recent.pop_front();
        }
    });
    let notice = notice.clone();
    cx.spawn(async move |cx| {
        if let Ok(clicked) = response.recv_async().await {
            cx.update(|cx| {
                if clicked {
                    crate::app::open_notification(&notice.message.tag, cx);
                } else {
                    notice.show_text(cx);
                }
            });
        }
    })
    .detach();
    Ok(())
}

fn toast_document(note: &SystemNotification, path: &Path) -> Result<XmlDocument> {
    let url = url::Url::from_file_path(std::path::absolute(path)?)
        .ok()
        .context("通知画像の URL を作れません")?;
    let document = XmlDocument::new()?;
    document.LoadXml(h!(r#"<toast>
        <visual><binding template="ToastGeneric">
            <text/><text/><image placement="appLogoOverride"/>
        </binding></visual>
        <audio silent="true"/>
    </toast>"#))?;
    // 記事名やパスに XML の特殊文字が含まれていても、マークアップとして読ませない。
    document
        .SelectSingleNode(h!("//text[1]"))?
        .SetInnerText(&note.title.as_str().into())?;
    document
        .SelectSingleNode(h!("//text[2]"))?
        .SetInnerText(&note.body.as_str().into())?;
    let image: XmlElement = document.SelectSingleNode(h!("//image"))?.cast()?;
    image.SetAttribute(h!("src"), &url.as_str().into())?;
    Ok(document)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_uses_a_local_logo_and_keeps_article_text_literal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ゲーム #1 & 2.png");
        std::fs::write(&path, include_bytes!("../../../assets/icons/tray.png"))?;
        let note = SystemNotification {
            tag: "gnn/news/42".into(),
            title: "A & B の新着".into(),
            body: "<更新> \"告知\"".into(),
            actions: Vec::new(),
        };
        let document = toast_document(&note, &path)?;
        let toast = ToastNotification::CreateToastNotification(&document)?;
        let content = toast.Content()?;
        let text = |xpath| -> Result<String> {
            Ok(String::from_utf16(
                &content.SelectSingleNode(xpath)?.InnerText()?,
            )?)
        };
        assert_eq!(text(h!("//text[1]"))?, note.title.as_str());
        assert_eq!(text(h!("//text[2]"))?, note.body.as_str());
        assert_eq!(text(h!("//audio/@silent"))?, "true");
        let src = text(h!("//image[@placement='appLogoOverride']/@src"))?;
        assert_eq!(url::Url::parse(&src)?.to_file_path().unwrap(), path);
        Ok(())
    }
}

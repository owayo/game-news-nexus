//! macOS の通知に PNG を添える。クリックは gpui が登録したデリゲートが
//! 通知の identifier をタグとして受け取る。

use std::path::Path;

use anyhow::{Context as _, Result, ensure};
use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2::runtime::Bool;
use objc2_foundation::{NSArray, NSBundle, NSError, NSString, NSURL};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationAttachment,
    UNNotificationRequest, UNUserNotificationCenter,
};

/// .app の外で通知センターを開くとプロセスが終了する。初回は許可の返事を待つ。
pub(super) async fn authorized() -> bool {
    let (send, recv) = flume::bounded(1);
    autoreleasepool(|_| {
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            return;
        }
        let completion = RcBlock::new(move |granted: Bool, _: *mut NSError| {
            let _ = send.try_send(granted.as_bool());
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &completion,
            );
    });
    recv.recv_async().await.unwrap_or(false)
}

pub(super) async fn show(tag: &str, title: &str, body: &str, path: &Path) -> Result<()> {
    let (send, recv) = flume::bounded(1);
    autoreleasepool(|_| -> Result<()> {
        let url = NSURL::from_file_path(path).context("通知画像の URL を作れません")?;
        // SAFETY: 追加のオプションは渡さない。画像の形式はファイル名の拡張子で決まる。
        let attachment = unsafe {
            UNNotificationAttachment::attachmentWithIdentifier_URL_options_error(
                &NSString::from_str("icon"),
                &url,
                None,
            )
        }
        .map_err(|err| anyhow::anyhow!("{}", err.localizedDescription()))?;
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        content.setAttachments(&NSArray::from_retained_slice(&[attachment]));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(tag),
            &content,
            None,
        );
        let completion = RcBlock::new(move |error: *mut NSError| {
            let _ = send.try_send(error.is_null());
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .addNotificationRequest_withCompletionHandler(&request, Some(&completion));
        Ok(())
    })?;
    ensure!(
        recv.recv_async().await?,
        "通知センターが画像付きの通知を受け付けませんでした"
    );
    Ok(())
}

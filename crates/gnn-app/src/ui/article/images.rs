//! 記事の画像と、画像に重ねるコピー・保存の操作。

use std::path::Path;

use anyhow::{Context as _, Result, bail};
use futures::AsyncReadExt as _;
use gnn_core::text::escape_html;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex};
use gpui_kit::http_client::{AsyncBody, HttpClient as _, http};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, Image, ImageFormat, InteractiveElement as _, IntoElement, MouseButton,
    ObjectFit, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, Window, div, img, px,
};
use scraper::{ElementRef, Html, Node};
use url::Url;

use crate::http_client::ImageLoader;
use crate::ui::components::open_web_url;

pub(super) enum Part {
    Html(SharedString),
    Image(ArticleImage),
}

pub(super) struct ArticleImage {
    url: Url,
    link: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
}

pub(super) fn parts(html: &str) -> Vec<Part> {
    if !html.contains("<img") {
        return vec![Part::Html(html.to_owned().into())];
    }
    let fragment = Html::parse_fragment(html);
    let mut parts = Vec::new();
    let mut text = String::new();
    partition(fragment.root_element(), &mut text, &mut parts);
    push_html(&mut text, &mut parts);
    if parts.iter().any(|part| matches!(part, Part::Image(_))) {
        parts
    } else {
        vec![Part::Html(html.to_owned().into())]
    }
}

fn push_html(text: &mut String, parts: &mut Vec<Part>) {
    if !text.trim().is_empty() {
        parts.push(Part::Html(std::mem::take(text).into()));
    }
}

fn partition(parent: ElementRef<'_>, text: &mut String, parts: &mut Vec<Part>) {
    for child in parent.children() {
        if let Some(element) = ElementRef::wrap(child) {
            if let Some(images) = image_block(element) {
                push_html(text, parts);
                parts.extend(images.into_iter().map(Part::Image));
            } else if element.value().name() == "div" && element.value().attrs().next().is_none() {
                let mut nested_html = String::new();
                let mut nested_parts = Vec::new();
                partition(element, &mut nested_html, &mut nested_parts);
                if nested_parts.is_empty() {
                    text.push_str(&element.html());
                } else {
                    push_html(text, parts);
                    push_html(&mut nested_html, &mut nested_parts);
                    parts.extend(nested_parts);
                }
            } else {
                text.push_str(&element.html());
            }
        } else if let Node::Text(value) = child.value() {
            text.push_str(&escape_html(value));
        }
    }
}

fn image_block(element: ElementRef<'_>) -> Option<Vec<ArticleImage>> {
    let mut images = Vec::new();
    for node in element.descendants() {
        match node.value() {
            Node::Text(text) if !text.trim().is_empty() => return None,
            Node::Element(tag) => match tag.name() {
                "img" => images.push(ArticleImage::from_element(ElementRef::wrap(node)?)?),
                "a" | "br" | "div" | "figure" | "p" | "span" => {}
                _ => return None,
            },
            _ => {}
        }
    }
    (!images.is_empty()).then_some(images)
}

impl ArticleImage {
    fn from_element(element: ElementRef<'_>) -> Option<Self> {
        let url = Url::parse(element.attr("src")?).ok()?;
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        let size = |attr| element.attr(attr)?.parse::<u32>().ok().filter(|px| *px > 0);
        Some(Self {
            url,
            link: element
                .ancestors()
                .filter_map(ElementRef::wrap)
                .find(|parent| parent.value().name() == "a")
                .and_then(|link| link.attr("href"))
                .map(str::to_owned),
            width: size("width"),
            height: size("height"),
        })
    }

    pub(super) fn render(&self, index: usize, cx: &App) -> impl IntoElement {
        const GROUP: &str = "article-image";
        let theme = cx.theme();
        let copy_url = self.url.clone();
        let save_url = self.url.clone();
        let picture = img(self.url.to_string())
            .object_fit(ObjectFit::Contain)
            .max_w_full()
            .when_some(self.width, |image, width| image.w(px(width as f32)))
            .when_some(self.height, |image, height| image.h(px(height as f32)));
        div()
            .id(("article-image", index))
            .group(GROUP)
            .relative()
            .self_start()
            .max_w_full()
            .child(
                div()
                    .id("image-link")
                    .when_some(self.link.clone(), |element, url| {
                        element
                            .cursor_pointer()
                            .on_click(move |_, _, cx| open_web_url(&url, cx))
                    })
                    .child(picture),
            )
            .child(
                h_flex()
                    .absolute()
                    .top_2()
                    .right_2()
                    .gap_1()
                    .p_1()
                    .rounded_md()
                    .bg(theme.background)
                    .shadow_sm()
                    .opacity(0.)
                    .group_hover(GROUP, |style| style.opacity(1.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new("copy-image")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Copy)
                            .tooltip("画像をコピー")
                            .on_click(move |_, window, cx| {
                                image_action(copy_url.clone(), Action::Copy, window, cx);
                            }),
                    )
                    .child(
                        Button::new("save-image")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Download)
                            .tooltip("画像を保存")
                            .on_click(move |_, window, cx| {
                                image_action(save_url.clone(), Action::Save, window, cx);
                            }),
                    ),
            )
    }
}

#[derive(Clone, Copy)]
enum Action {
    Copy,
    Save,
}

fn image_action(url: Url, action: Action, window: &mut Window, cx: &mut App) {
    let loader = cx.global::<ImageLoader>().0.clone();
    window
        .spawn(cx, async move |cx| {
            let name_url = url.clone();
            let result: Result<Option<&str>> = async {
                let image = cx
                    .background_executor()
                    .spawn(async move {
                        let request = http::Request::builder()
                            .uri(url.as_str())
                            .body(AsyncBody::default())?;
                        let mut body = loader.send(request).await?.into_body();
                        let mut bytes = Vec::new();
                        body.read_to_end(&mut bytes).await?;
                        let format = image_format(&bytes)?;
                        Ok::<_, anyhow::Error>(Image::from_bytes(format, bytes))
                    })
                    .await?;

                match action {
                    Action::Copy => {
                        cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_image(&image)))?;
                        Ok(Some("画像をコピーしました"))
                    }
                    Action::Save => {
                        let name = file_name(&name_url, image.format);
                        let dirs = directories::UserDirs::new();
                        let directory = dirs
                            .as_ref()
                            .map(|dirs| dirs.download_dir().unwrap_or(dirs.home_dir()))
                            .unwrap_or(Path::new("."));
                        let receiver =
                            cx.update(|_, cx| cx.prompt_for_new_path(directory, Some(&name)))?;
                        let Some(path) = receiver.await?? else {
                            return Ok(None);
                        };
                        cx.background_executor()
                            .spawn(async move { std::fs::write(path, image.bytes) })
                            .await
                            .context("ファイルに書き込めません")?;
                        Ok(Some("画像を保存しました"))
                    }
                }
            }
            .await;
            let notification = match result {
                Ok(Some(message)) => Notification::success(message),
                Ok(None) => return,
                Err(error) => Notification::error(format!("画像を処理できません。{error:#}")),
            };
            let _ = cx.update(|window, cx| window.push_notification(notification, cx));
        })
        .detach();
}

fn image_format(bytes: &[u8]) -> Result<ImageFormat> {
    use image::ImageFormat as Format;
    let format = match image::guess_format(bytes) {
        Ok(Format::Png) => ImageFormat::Png,
        Ok(Format::Jpeg) => ImageFormat::Jpeg,
        Ok(Format::WebP) => ImageFormat::Webp,
        Ok(Format::Gif) => ImageFormat::Gif,
        Ok(Format::Bmp) => ImageFormat::Bmp,
        Ok(Format::Tiff) => ImageFormat::Tiff,
        Ok(Format::Ico) => ImageFormat::Ico,
        Ok(Format::Pnm) => ImageFormat::Pnm,
        _ if String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).contains("<svg") => {
            ImageFormat::Svg
        }
        _ => bail!("画像の形式が分かりません"),
    };
    Ok(format)
}

fn file_name(url: &Url, format: ImageFormat) -> String {
    let name = url
        .path_segments()
        .and_then(Iterator::last)
        .unwrap_or_default();
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let stem = stem
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        .take(80)
        .collect::<String>();
    let stem = if stem.is_empty() { "image" } else { &stem };
    format!("{stem}.{}", format.extension())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_keep_their_order_and_click_destination() {
        let parts = parts(concat!(
            "<p>前</p><div><div>",
            "<p><a href=\"https://example.com/\"><img src=\"https://example.com/a.png?t=1&amp;s=2\" width=\"320\"></a></p>",
            "</div></div><p>後</p><img src=\"https://example.com/b.jpg\">"
        ));
        let [
            Part::Html(before),
            Part::Image(first),
            Part::Html(after),
            Part::Image(second),
        ] = parts.as_slice()
        else {
            panic!("本文と画像の並びが変わった");
        };
        assert_eq!(before.as_ref(), "<p>前</p>");
        assert_eq!(after.as_ref(), "<p>後</p>");
        assert_eq!(first.url.as_str(), "https://example.com/a.png?t=1&s=2");
        assert_eq!(first.link.as_deref(), Some("https://example.com/"));
        assert_eq!(first.width, Some(320));
        assert_eq!(second.url.as_str(), "https://example.com/b.jpg");
    }

    #[test]
    fn images_in_formatted_text_keep_the_original_html() {
        let html = "<table><tr><td>状態<img src=\"https://example.com/a.png\"></td></tr></table>";
        assert!(matches!(parts(html).as_slice(), [Part::Html(body)] if body.as_ref() == html));
    }

    #[test]
    fn save_name_uses_the_image_format_and_skips_url_parameters() {
        let url = Url::parse("https://example.com/banners/title.jpg?token=hidden").unwrap();
        assert_eq!(file_name(&url, ImageFormat::Webp), "title.webp");
    }
}

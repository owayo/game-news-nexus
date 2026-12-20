//! ゲームのアイコンの切り抜きと保存。
//!
//! 利用者が選んだ画像から正方形を切り抜き、256px の PNG にしてデータの `icons` に置く。
//! ファイル名に保存した時刻を入れ、差し替えたときに古い画像が表示に残らないようにする。

use std::collections::HashSet;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use gnn_fetch::ImageCache;
use image::GenericImageView as _;
use image::imageops::FilterType;

#[cfg(windows)]
mod exe;

/// 保存するアイコンの一辺 (px)。
pub const ICON_SIZE: u32 = 256;

/// 切り抜く正方形。表示上の座標 (画像を縮小・拡大して見せている座標) で持つ。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Selection {
    pub x: f32,
    pub y: f32,
    pub size: f32,
}

impl Selection {
    /// 表示範囲に収まる最大の正方形を中央に置く。
    pub fn centered(view_width: f32, view_height: f32) -> Self {
        let size = view_width.min(view_height);
        Self {
            x: (view_width - size) / 2.0,
            y: (view_height - size) / 2.0,
            size,
        }
    }

    /// 表示範囲からはみ出さないように直す。
    pub fn clamp(self, view_width: f32, view_height: f32, min_size: f32) -> Self {
        let max_size = view_width.min(view_height);
        let size = self.size.clamp(min_size.min(max_size), max_size);
        Self {
            x: self.x.clamp(0.0, view_width - size),
            y: self.y.clamp(0.0, view_height - size),
            size,
        }
    }

    /// 元の画像のピクセル座標 (x, y, 一辺) にする。`scale` は表示 1px あたりの元画像の px。
    pub fn to_source(self, scale: f32, image_width: u32, image_height: u32) -> (u32, u32, u32) {
        let max = image_width.min(image_height).max(1);
        let size = ((self.size * scale).round() as u32).clamp(1, max);
        let x = ((self.x * scale).round() as u32).min(image_width - size);
        let y = ((self.y * scale).round() as u32).min(image_height - size);
        (x, y, size)
    }
}

/// ファイル選択で指定された画像、または Windows の実行ファイルのアイコンを読む。
pub fn load_file(path: &Path) -> Result<image::DynamicImage> {
    #[cfg(windows)]
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return exe::extract(path)
            .with_context(|| format!("{} のアイコンを読み込めません", path.display()));
    }
    image::open(path).with_context(|| {
        format!(
            "{} を画像として読めません (PNG・JPEG・GIF・WebP・BMP・ICO に対応)",
            path.display()
        )
    })
}

/// 元の画像から正方形を切り抜き、アイコンとして保存する。保存先のパスを返す。
pub fn save_cropped(
    image: &image::DynamicImage,
    (x, y, size): (u32, u32, u32),
    icons_dir: &Path,
    source_id: &str,
) -> Result<PathBuf> {
    let icon =
        image
            .crop_imm(x, y, size, size)
            .resize_exact(ICON_SIZE, ICON_SIZE, FilterType::Lanczos3);
    fs::create_dir_all(icons_dir)
        .with_context(|| format!("{} を作成できません", icons_dir.display()))?;
    let stamp = chrono::Utc::now().timestamp_millis();
    let path = icons_dir.join(format!("{source_id}-{stamp}.png"));
    icon.save_with_format(&path, image::ImageFormat::Png)
        .with_context(|| format!("{} を保存できません", path.display()))?;
    Ok(path)
}

/// 通知に渡す PNG を作る。macOS は添付したファイルを移動するので、手元のアイコンも
/// キャッシュの画像も直接渡さない。通知のためだけに通信はしない。
pub fn notification_icon(cache: &ImageCache, dir: &Path, icon: &str) -> Result<PathBuf> {
    let icon = icon.trim();
    let image = if icon.starts_with("https://") || icon.starts_with("http://") {
        let cached = cache.read_checked(icon);
        decode_icon(
            cached
                .state
                .bytes()
                .context("アイコンをキャッシュから読めません")?,
        )?
    } else {
        let path = if icon.starts_with("file://") {
            url::Url::parse(icon)?
                .to_file_path()
                .ok()
                .context("アイコンのパスが不正です")?
        } else {
            PathBuf::from(icon)
        };
        decode_icon(&fs::read(path)?)?
    };
    // 一覧と同じく中央の正方形を使う。ICO や WebP も OS が読める PNG にそろえる。
    let (w, h) = image.dimensions();
    let side = w.min(h);
    let square = image.view((w - side) / 2, (h - side) / 2, side, side);
    let png = gnn_icons::resize_icon(&*square, 128);
    fs::create_dir_all(dir)?;
    let id = getrandom::u64().map_err(|err| anyhow::anyhow!("{err}"))?;
    let path = dir.join(format!("{id:016x}.png"));
    png.save(&path)?;
    Ok(path)
}

fn decode_icon(bytes: &[u8]) -> Result<image::DynamicImage> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?)
}

/// 作ったばかりのアイコンは消さない。切り抜いて保存してから購読に書くまでの間に、
/// ほかの変更で片付けが走っても消えないようにする。
const PRUNE_GRACE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// どのソースからも使われていないアイコンを消す。`icons_dir` の中のファイルだけを対象にし、
/// 作ってから [`PRUNE_GRACE`] たっていないものは残す。
pub fn prune(icons_dir: &Path, in_use: &[String]) -> Result<usize> {
    prune_older_than(icons_dir, in_use, PRUNE_GRACE)
}

pub(crate) fn prune_older_than(
    icons_dir: &Path,
    in_use: &[String],
    grace: std::time::Duration,
) -> Result<usize> {
    let in_use: HashSet<PathBuf> = in_use
        .iter()
        .map(PathBuf::from)
        .filter_map(|path| fs::canonicalize(path).ok())
        .collect();
    let Ok(entries) = fs::read_dir(icons_dir) else {
        return Ok(0);
    };
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let recent = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| now.duration_since(modified).unwrap_or_default() < grace);
        if recent {
            continue;
        }
        let canonical = fs::canonicalize(&path).unwrap_or(path.clone());
        if !in_use.contains(&canonical) && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn notification_converts_a_cached_favicon_and_rejects_damaged_images() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(dir.path().join("images"));
        let output = dir.path().join("notification-icons");
        let url = "https://example.com/favicon.ico";
        assert!(notification_icon(&cache, &output, url).is_err());
        cache
            .write(url, include_bytes!("../assets/icons/app.ico"))
            .unwrap();
        let path = notification_icon(&cache, &output, &format!(" {url}#icon ")).unwrap();
        assert_eq!(path.extension().unwrap(), "png");
        assert_eq!(image::open(&path).unwrap().dimensions(), (128, 128));
        // 画像としては読めても、保存時の情報と違っていれば通知に使わない。
        fs::write(
            cache.path_for(url),
            include_bytes!("../assets/icons/tray.png"),
        )
        .unwrap();
        assert!(notification_icon(&cache, &output, url).is_err());
        cache.write(url, b"invalid").unwrap();
        assert!(notification_icon(&cache, &output, url).is_err());
    }

    #[test]
    fn notification_copies_the_center_without_moving_the_local_icon() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(dir.path().join("images"));
        let output = dir.path().join("notification-icons");
        let path = dir.path().join("ゲーム #1.png");
        let image = image::RgbaImage::from_fn(256, 128, |x, _| {
            if (64..192).contains(&x) {
                image::Rgba([0, 0, 255, 128])
            } else {
                image::Rgba([255, 0, 0, 255])
            }
        });
        image.save(&path).unwrap();
        let first = notification_icon(&cache, &output, path.to_str().unwrap()).unwrap();
        let url = url::Url::from_file_path(&path).unwrap();
        let second = notification_icon(&cache, &output, url.as_str()).unwrap();
        assert_ne!(first, second);
        fs::remove_file(first).unwrap();
        assert_eq!(image::open(path).unwrap().into_rgba8(), image);
        let saved = image::open(second).unwrap().into_rgba8();
        assert_eq!(saved.dimensions(), (128, 128));
        assert!(saved.pixels().all(|p| p.0 == [0, 0, 255, 128]));
    }

    #[test]
    fn selection_starts_centered_and_stays_inside() {
        let selection = Selection::centered(360.0, 200.0);
        assert_eq!(
            selection,
            Selection {
                x: 80.0,
                y: 0.0,
                size: 200.0
            }
        );

        let moved = Selection {
            x: 300.0,
            y: -20.0,
            size: 120.0,
        }
        .clamp(360.0, 200.0, 24.0);
        assert_eq!(
            moved,
            Selection {
                x: 240.0,
                y: 0.0,
                size: 120.0
            }
        );

        let too_big = Selection {
            x: 0.0,
            y: 0.0,
            size: 999.0,
        }
        .clamp(360.0, 200.0, 24.0);
        assert_eq!(too_big.size, 200.0);
        let too_small = Selection {
            x: 10.0,
            y: 10.0,
            size: 2.0,
        }
        .clamp(360.0, 200.0, 24.0);
        assert_eq!(too_small.size, 24.0);
    }

    #[test]
    fn converts_to_source_pixels() {
        // 1000x500 の画像を 360x180 で見せているとき。
        let scale = 1000.0 / 360.0;
        let selection = Selection::centered(360.0, 180.0);
        assert_eq!(selection.to_source(scale, 1000, 500), (250, 0, 500));
        let edge = Selection {
            x: 180.0,
            y: 0.0,
            size: 180.0,
        };
        assert_eq!(edge.to_source(scale, 1000, 500), (500, 0, 500));
    }

    #[test]
    fn crops_saves_and_prunes_icons() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("banner.png");
        let mut banner = image::RgbaImage::new(300, 120);
        for (x, _, pixel) in banner.enumerate_pixels_mut() {
            *pixel = if x < 150 {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 0, 255, 255])
            };
        }
        banner.save(&source).unwrap();
        let source = load_file(&source).unwrap();

        let icons = dir.path().join("icons");
        let saved = save_cropped(&source, (180, 0, 120), &icons, "game").unwrap();
        let icon = image::open(&saved).unwrap().to_rgba8();
        assert_eq!(icon.dimensions(), (ICON_SIZE, ICON_SIZE));
        // 右半分 (青) だけを切り抜いている。
        assert_eq!(icon.get_pixel(128, 128), &image::Rgba([0, 0, 255, 255]));

        let other = save_cropped(&source, (0, 0, 120), &icons, "old").unwrap();
        // 作ったばかりのものは、使っていなくても残す。
        assert_eq!(prune(&icons, &[saved.display().to_string()]).unwrap(), 0);
        assert!(other.exists());
        let in_use = [saved.display().to_string()];
        assert_eq!(
            prune_older_than(&icons, &in_use, std::time::Duration::ZERO).unwrap(),
            1
        );
        assert!(saved.exists());
        assert!(!other.exists());

        assert!(load_file(&dir.path().join("missing.png")).is_err());
    }
}

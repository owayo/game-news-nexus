//! Windows のトレイは文字を添えられないので、アイコンの右上に未読数を描く。

use image::{Rgba, RgbaImage};

use crate::ui::theme::Palette;

/// 16px で「8」の上下に 2 × 2px ずつ空きが残るよう、4 列 7 行で描く。最後は「+」。
const GLYPHS: [[u8; 7]; 11] = [
    [0b0110, 0b1001, 0b1001, 0b1001, 0b1001, 0b1001, 0b0110],
    [0b0010, 0b0110, 0b1010, 0b0010, 0b0010, 0b0010, 0b1111],
    [0b0110, 0b1001, 0b0001, 0b0010, 0b0100, 0b1000, 0b1111],
    [0b1110, 0b0001, 0b0001, 0b0110, 0b0001, 0b0001, 0b1110],
    [0b1001, 0b1001, 0b1001, 0b1111, 0b0001, 0b0001, 0b0001],
    [0b1111, 0b1000, 0b1000, 0b1110, 0b0001, 0b0001, 0b1110],
    [0b0110, 0b1000, 0b1000, 0b1110, 0b1001, 0b1001, 0b0110],
    [0b1111, 0b0001, 0b0001, 0b0010, 0b0100, 0b0100, 0b0100],
    [0b0110, 0b1001, 0b1001, 0b0110, 0b1001, 0b1001, 0b0110],
    [0b0110, 0b1001, 0b1001, 0b0111, 0b0001, 0b0001, 0b0110],
    [0b0000, 0b0000, 0b0100, 0b1110, 0b0100, 0b0000, 0b0000],
];

#[cfg(windows)]
pub(super) fn render(original: &RgbaImage, label: Option<&str>) -> RgbaImage {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};

    // SAFETY: 有効な指標を渡して小さいアイコンの幅を読むだけ。
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
    render_at(original, label, size as u32)
}

fn render_at(original: &RgbaImage, label: Option<&str>, size: u32) -> RgbaImage {
    let Some(label) = label else {
        return original.clone();
    };

    // tray.svg の 16 × 16 の格子に合わせ、下の余白にゲームパッドを 2px ずらす。
    let side = original.width();
    let scale = side / 16;
    let mut image = RgbaImage::new(side, side);
    image::imageops::replace(&mut image, original, 0, i64::from(2 * scale));

    // 明暗どちらのタスクバーでも読めるように、青地に白い縁と数字を置く。
    let [_, r, g, b] = Palette::LINK_BLUE.to_be_bytes();
    let background = Rgba([r, g, b, 255]);
    let ink = Rgba([255; 4]);
    // 字間は 1px、周囲は 2px。「99+」は右の余白が 1px になるので、白い縁を細くする。
    let advance = 5 * scale;
    let left = side.saturating_sub(advance * label.len() as u32 + 3 * scale);
    let height = (GLYPHS[0].len() as u32 + 4) * scale;
    let radius = 3 * scale;
    let border_width = if left == 0 { scale / 4 } else { scale / 2 };
    for y in 0..height {
        for x in left..side {
            let dx = radius.saturating_sub((x - left).min(side - 1 - x));
            let dy = radius.saturating_sub(y.min(height - 1 - y));
            let distance = dx * dx + dy * dy;
            if distance <= radius.pow(2) {
                let border = distance > (radius - border_width).pow(2);
                image.put_pixel(x, y, if border { ink } else { background });
            }
        }
    }

    let dot = RgbaImage::from_pixel(scale, scale, ink);
    for (index, ch) in label.bytes().enumerate() {
        let glyph = match ch {
            b'+' => 10,
            digit => usize::from(digit - b'0'),
        };
        let start = left + 2 * scale + index as u32 * advance;
        for (row, bits) in GLYPHS[glyph].iter().enumerate() {
            for col in 0..4 {
                if bits & (0b1000 >> col) != 0 {
                    let x = start + col * scale;
                    let y = (row as u32 + 2) * scale;
                    image::imageops::replace(&mut image, &dot, x.into(), y.into());
                }
            }
        }
    }
    // Windows に縮小を任せると 125% などで字の線幅がばらつく。幅を取得できないときは原寸で渡す。
    if (1..side).contains(&size) {
        gnn_icons::resize_icon(&image, size)
    } else {
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tray::unread_label;

    #[test]
    fn counters_and_spacing_survive_at_16px() {
        let original = RgbaImage::new(64, 64);
        // 縮小時の中間色を許しつつ、白い線と青い余白を区別する。
        let row = |icon: &RgbaImage, y, columns: std::ops::Range<u32>| {
            columns
                .map(|x| {
                    if icon.get_pixel(x, y)[1] > 180 {
                        '#'
                    } else {
                        '.'
                    }
                })
                .collect::<String>()
        };
        let digits = render_at(&original, Some("88"), 16);
        for y in [3, 4, 6, 7] {
            assert_eq!(row(&digits, y, 5..14), "#..#.#..#");
        }
        assert_eq!(row(&digits, 5, 5..14), ".##...##.");

        let overflow = render_at(&original, Some("99+"), 16);
        assert_eq!(row(&overflow, 4, 11..16), "..#..");
        assert_eq!(row(&overflow, 5, 11..16), ".###.");
        assert_eq!(row(&overflow, 6, 11..16), "..#..");
    }

    #[test]
    fn each_count_has_a_distinct_icon_and_zero_restores_the_original() {
        let original = image::load_from_memory(include_bytes!("../../assets/icons/tray.png"))
            .unwrap()
            .into_rgba8();
        assert_eq!(original.dimensions(), (64, 64));
        for size in [16, 20, 24, 32] {
            let icon = |count| render_at(&original, unread_label(count, true).as_deref(), size);
            assert_eq!(icon(0), original);
            let mut seen = std::collections::HashSet::new();
            for count in 1..=100 {
                let image = icon(count);
                assert_eq!(image.dimensions(), (size, size));
                assert!(seen.insert(image.into_raw()), "{size}px で未読 {count} 件");
            }
            assert_eq!(icon(101), icon(100));
        }
        assert_eq!(render_at(&original, Some("1"), 0).dimensions(), (64, 64));
    }
}

//! Windows のトレイは文字を添えられないので、アイコンの右上に未読数を描く。

use image::{Rgba, RgbaImage};

use crate::ui::theme::Palette;

/// 16px に縮小したときも線が 1px 残るよう、3 列 5 行で数字を描く。最後は「+」。
const GLYPHS: [[u8; 5]; 11] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
    [0b000, 0b010, 0b111, 0b010, 0b000],
];

pub(super) fn render(original: &RgbaImage, label: Option<&str>) -> RgbaImage {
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
    let left = side - (4 * label.len() as u32 + 3) * scale;
    let height = 9 * scale;
    let radius = 3 * scale;
    for y in 0..height {
        for x in left..side {
            let dx = radius.saturating_sub((x - left).min(side - 1 - x));
            let dy = radius.saturating_sub(y.min(height - 1 - y));
            let distance = dx * dx + dy * dy;
            if distance <= radius.pow(2) {
                let border = distance > (radius - scale / 2).pow(2);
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
        let start = left + (2 + 4 * index as u32) * scale;
        for (row, bits) in GLYPHS[glyph].iter().enumerate() {
            for col in 0..3 {
                if bits & (0b100 >> col) != 0 {
                    let x = start + col * scale;
                    let y = (row as u32 + 2) * scale;
                    image::imageops::replace(&mut image, &dot, x.into(), y.into());
                }
            }
        }
    }
    image
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tray::unread_label;

    #[test]
    fn each_count_has_a_distinct_icon_and_zero_restores_the_original() {
        let original = image::load_from_memory(include_bytes!("../../assets/icons/tray.png"))
            .unwrap()
            .into_rgba8();
        assert_eq!(original.dimensions(), (64, 64));
        let icon = |count| render(&original, unread_label(count, true).as_deref());
        let mut seen = std::collections::HashSet::new();
        for count in 0..=100 {
            let image = icon(count);
            assert_eq!(image.dimensions(), original.dimensions());
            let small = image::imageops::thumbnail(&image, 16, 16);
            assert!(seen.insert(small.into_raw()), "未読 {count} 件");
        }
        assert_eq!(icon(101), icon(100));
        assert_eq!(icon(0), original);
    }
}

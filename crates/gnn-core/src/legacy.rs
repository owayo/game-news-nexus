//! `game_info.jsonl` 形式の記事の読み書き。
//!
//! 1 行 1 記事で `{"game", "time", "title", "body", "time_range"}` を持つ。
//! 元の記事 ID や URL は持たないため、取り込んだ記事は `legacy:` で始まる ID になる。
//! `time_range` (メンテナンスやイベントの日付) は読み捨て、予定は取り込んだ本文から読み直す。

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead as _, BufReader, BufWriter, Write as _};
use std::path::Path;

use anyhow::{Context as _, Result};
use chrono::{DateTime, Datelike as _, NaiveDate};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::entry::{Entry, EntryDraft, Published, list_signature};

/// 読む行。`time_range` などほかの項目は読み捨てる。
#[derive(Debug, Deserialize)]
struct LegacyRow {
    game: String,
    time: i64,
    title: String,
    #[serde(default)]
    body: String,
}

/// 書く行。旧アプリは `time_range` があることを前提に読むので、空でも必ず書く。
#[derive(Debug, Serialize)]
struct LegacyOutput<'a> {
    game: &'a str,
    time: i64,
    title: &'a str,
    body: &'a str,
    time_range: Vec<(i32, u32, u32)>,
}

/// 旧形式から読んだ記事。
#[derive(Debug, Default)]
pub struct LegacyImport {
    /// ソース ID と記事。
    pub rows: Vec<(String, EntryDraft)>,
    /// 読めなかった行の番号 (1 始まり)。
    pub skipped: Vec<usize>,
}

/// 旧形式を読む。読めない行 (UTF-8 でない行・JSON として読めない行など) は飛ばし、その行番号を残す。
pub fn read_jsonl(path: &Path) -> Result<LegacyImport> {
    let file = File::open(path).with_context(|| format!("{} を開けません", path.display()))?;
    let mut rows = Vec::new();
    let mut skipped = Vec::new();
    // 行はバイト列で読んでから UTF-8 として読む (`lines()` は UTF-8 でない行で誤りを返し、取り込み全体が
    // 止まる)。行の終わりの CR は、前後の空白と一緒に外す。
    for (index, line) in BufReader::new(file).split(b'\n').enumerate() {
        let line = line.with_context(|| format!("{} を読めません", path.display()))?;
        let Ok(line) = std::str::from_utf8(&line) else {
            skipped.push(index + 1);
            continue;
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<LegacyRow>(line) else {
            skipped.push(index + 1);
            continue;
        };
        let Some(at) = DateTime::from_timestamp(row.time, 0) else {
            skipped.push(index + 1);
            continue;
        };
        let external_id = format!(
            "legacy:{}",
            list_signature(&[Some(&row.title), Some(&row.time.to_string())])
        );
        rows.push((
            row.game,
            EntryDraft {
                external_id,
                title: row.title.clone(),
                url: None,
                published: Some(Published::datetime(at)),
                body_html: Some(row.body.clone()),
                image_url: None,
                note: None,
                list_signature: String::new(),
            },
        ));
    }
    Ok(LegacyImport { rows, skipped })
}

/// 書き出した画像の名前。JSONL のあるフォルダ以外のパスは受け付けない。
pub const IMAGE_PREFIX: &str = "game_info-image-";

fn image_digest(name: &str) -> Option<&str> {
    let (digest, extension) = name.strip_prefix(IMAGE_PREFIX)?.split_once('.')?;
    (matches!(extension, "png" | "jpg" | "gif" | "webp" | "bmp" | "ico")
        && digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    .then_some(digest)
}

/// 旧形式で書き出した画像を読む。別のファイルへのリンクや、内容が違うものは使わない。
pub fn read_image(dir: &Path, name: &str) -> Option<Vec<u8>> {
    let digest = image_digest(name)?;
    let path = dir.join(name);
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    (hex::encode(Sha256::digest(&bytes)) == digest).then_some(bytes)
}

/// JSONL と同じフォルダに画像を置き、本文用の相対参照を返す。既存ファイルは上書きしない。
pub fn write_image(dir: &Path, bytes: &[u8], extension: &str) -> Result<String> {
    let name = format!(
        "{IMAGE_PREFIX}{}.{extension}",
        hex::encode(Sha256::digest(bytes))
    );
    anyhow::ensure!(image_digest(&name).is_some(), "画像の拡張子が不正です");
    std::fs::create_dir_all(dir)?;
    let path = dir.join(&name);
    match File::create_new(&path) {
        Ok(mut file) => {
            if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
                drop(file);
                let _ = std::fs::remove_file(path);
                return Err(err.into());
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            anyhow::ensure!(
                read_image(dir, &name).as_deref() == Some(bytes),
                "{name} がすでにあり、画像の内容を確認できません"
            );
        }
        Err(err) => return Err(err.into()),
    }
    Ok(name)
}

/// 旧形式で書き出す。新しい順に並べた記事と、記事ごとの `time_range` の日付
/// (`agenda::legacy_dates` で予定の表から作る) を受け取る。
pub fn write_jsonl(
    path: &Path,
    rows: &[(String, Entry)],
    dates: &HashMap<i64, Vec<NaiveDate>>,
) -> Result<()> {
    let mut bytes = Vec::new();
    {
        let mut writer = BufWriter::new(&mut bytes);
        for (source_id, entry) in rows {
            let row = LegacyOutput {
                game: source_id,
                time: entry.summary.sort_at.timestamp(),
                title: &entry.summary.title,
                body: &entry.body_html,
                time_range: dates
                    .get(&entry.summary.id)
                    .into_iter()
                    .flatten()
                    .map(|date| (date.year(), date.month(), date.day()))
                    .collect(),
            };
            serde_json::to_writer(&mut writer, &row)?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
    }
    crate::config::write_atomic(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Channel;
    use crate::store::{EntryQuery, Store};
    use chrono::Utc;

    #[test]
    fn legacy_image_round_trip_needs_only_the_jsonl_and_its_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = b"image bytes";
        let src = write_image(dir.path(), bytes, "png").unwrap();
        assert_eq!(write_image(dir.path(), bytes, "png").unwrap(), src);
        let body = format!(r#"<img src="{src}">"#);
        let path = dir.path().join("game_info.jsonl");
        let row = serde_json::json!({"game":"game","time":1770908400,"title":"告知","body":body});
        std::fs::write(&path, row.to_string()).unwrap();
        let mut store = Store::open_in_memory().unwrap();
        store
            .import_legacy(&read_jsonl(&path).unwrap().rows, Utc::now())
            .unwrap();
        write_jsonl(&path, &store.legacy_rows().unwrap(), &HashMap::new()).unwrap();
        let loaded = read_jsonl(&path).unwrap();
        assert_eq!(loaded.rows[0].1.body_html.as_ref(), Some(&body));
        assert_eq!(read_image(dir.path(), &src).unwrap(), bytes);
    }

    #[test]
    fn legacy_images_reject_other_paths_and_do_not_overwrite_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = b"image bytes";
        let src = write_image(dir.path(), bytes, "png").unwrap();
        let child = dir.path().join("child");
        std::fs::create_dir(&child).unwrap();
        assert!(read_image(&child, &format!("../{src}")).is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join(&src), child.join(&src)).unwrap();
            assert!(read_image(&child, &src).is_none());
            assert!(write_image(&child, bytes, "png").is_err());
        }
        assert!(read_image(dir.path(), &format!("./{src}")).is_none());
        assert!(write_image(dir.path(), bytes, "png/../other").is_err());
        let path = dir.path().join(&src);
        std::fs::write(&path, b"other bytes").unwrap();
        assert!(read_image(dir.path(), &src).is_none());
        assert!(write_image(dir.path(), bytes, "png").is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"other bytes");
    }

    #[test]
    fn imports_and_exports_legacy_rows() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("game_info.jsonl");
        std::fs::write(
            &input,
            concat!(
                r#"{"game": "edens", "time": 1770908400, "title": "臨時メンテナンス終了のお知らせ", "body": "<p><img src=\"http://asset.localhost/C:/temp/images/a.png\"></p>", "time_range": []}"#,
                "\n",
                "not json\n",
                r#"{"game": "tenkei", "time": 1770822000, "title": "アップデートのお知らせ", "body": "<p>本文</p>", "time_range": [[2026, 2, 12]]}"#,
                "\n"
            ),
        )
        .unwrap();

        let LegacyImport { rows, skipped } = read_jsonl(&input).unwrap();
        assert_eq!(skipped, vec![2]);
        assert_eq!(rows.len(), 2);
        assert!(
            rows[0]
                .1
                .body_html
                .as_deref()
                .unwrap()
                .contains("http://asset.localhost/C:/temp/images/a.png")
        );
        assert_eq!(rows[1].1.title, "アップデートのお知らせ");

        let mut store = Store::open_in_memory().unwrap();
        assert_eq!(store.import_legacy(&rows, Utc::now()).unwrap(), 2);
        let entries = store.query(&EntryQuery::channel(Channel::News)).unwrap();
        assert_eq!(entries.len(), 2);

        // 旧形式の `time_range` は読み捨て、書き出すときは予定の表から作った日付を書く。
        let tenkei = entries
            .iter()
            .find(|entry| entry.source_id == "tenkei")
            .unwrap()
            .id;
        let dates = HashMap::from([(tenkei, vec![NaiveDate::from_ymd_opt(2026, 2, 13).unwrap()])]);
        let output = dir.path().join("out.jsonl");
        write_jsonl(&output, &store.legacy_rows().unwrap(), &dates).unwrap();
        let text = std::fs::read_to_string(&output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("\"game\":\"edens\""));
        assert!(lines[0].contains("\"time_range\":[]"), "{}", lines[0]);
        assert!(lines[1].contains("[[2026,2,13]]"), "{}", lines[1]);
    }

    #[test]
    fn skips_lines_that_are_not_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("game_info.jsonl");
        // 題名のほかは正しい行。
        let row = |title: &[u8]| {
            let mut line = br#"{"game": "edens", "time": 1770908400, "title": ""#.to_vec();
            line.extend_from_slice(title);
            line.extend_from_slice(br#"", "body": ""}"#);
            line
        };
        let mut bytes = Vec::new();
        bytes.extend(row("最初のお知らせ".as_bytes()));
        bytes.extend_from_slice(b"\r\n");
        // 別の文字コード (Shift_JIS の「お知らせ」) で書かれた行。
        bytes.extend(row(b"\x82\xa8\x92\x6d\x82\xe7\x82\xb9"));
        bytes.push(b'\n');
        // 文字の途中 (「壊」の 3 バイトのうち 2 バイト) で切れた行。
        bytes.extend(row(&[b"\xe5\xa3".as_slice(), "れた行".as_bytes()].concat()));
        bytes.push(b'\n');
        bytes.extend(row("最後のお知らせ".as_bytes()));
        std::fs::write(&input, bytes).unwrap();

        // 読めない行は飛ばして、その行の番号を残し、ほかの行は取り込む (前は取り込み全体が失敗した)。
        let LegacyImport { rows, skipped } = read_jsonl(&input).unwrap();
        assert_eq!(skipped, vec![2, 3]);
        let titles: Vec<&str> = rows.iter().map(|(_, draft)| draft.title.as_str()).collect();
        assert_eq!(titles, ["最初のお知らせ", "最後のお知らせ"]);
    }
}

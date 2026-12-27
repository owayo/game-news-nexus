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

use crate::entry::{EntryDraft, Published, list_signature};

/// 読む行。`time_range` などほかの項目は読み捨てる。
#[derive(Debug, Deserialize)]
pub(crate) struct LegacyRow {
    pub game: String,
    pub time: i64,
    pub title: String,
    #[serde(default)]
    pub body: String,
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

/// 旧形式の `time_range` に書く日付 (この PC の地域時刻の暦日)。
pub(crate) fn legacy_dates(items: &[crate::agenda::AgendaItem]) -> HashMap<i64, Vec<NaiveDate>> {
    let mut by_entry: HashMap<i64, Vec<_>> = HashMap::new();
    for item in items {
        by_entry.entry(item.entry_id).or_default().push(item);
    }
    by_entry
        .into_iter()
        .map(|(id, items)| (id, crate::agenda::legacy_dates(items, &chrono::Local)))
        .filter(|(_, dates)| !dates.is_empty())
        .collect()
}

/// 画像のコピー、記事の読み出し、最後の flush まで済んでからファイルを置き換える。
pub(crate) fn write_jsonl(
    path: &Path,
    rows: impl IntoIterator<Item = Result<(i64, LegacyRow)>>,
    dates: &HashMap<i64, Vec<NaiveDate>>,
) -> Result<()> {
    crate::config::write_atomic_with(path, |file| {
        let mut writer = BufWriter::new(file);
        for row in rows {
            let (id, entry) = row?;
            let row = LegacyOutput {
                game: &entry.game,
                time: entry.time,
                title: &entry.title,
                body: &entry.body,
                time_range: dates
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .map(|date| (date.year(), date.month(), date.day()))
                    .collect(),
            };
            serde_json::to_writer(&mut writer, &row)?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        Ok(())
    })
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
        store
            .export_legacy(&path, &Default::default(), Utc::now(), |_, _| Ok(()))
            .unwrap();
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
        let rows = entries.iter().map(|entry| {
            Ok((
                entry.id,
                LegacyRow {
                    game: entry.source_id.clone(),
                    time: entry.sort_at.timestamp(),
                    title: entry.title.clone(),
                    body: store.entry(entry.id)?.unwrap().body_html,
                },
            ))
        });
        write_jsonl(&output, rows, &dates).unwrap();
        let text = std::fs::read_to_string(&output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("\"game\":\"edens\""));
        assert!(lines[0].contains("\"time_range\":[]"), "{}", lines[0]);
        assert!(lines[1].contains("[[2026,2,13]]"), "{}", lines[1]);
    }

    #[test]
    fn exports_legacy_dates_per_entry() {
        use crate::agenda::{self, AgendaDetail, AgendaItem};
        use crate::schedule::{Disposition, Window};
        let now = Utc::now();
        let item = |entry_id: i64, disposition| AgendaItem {
            entry_id,
            source_id: "game".into(),
            detail: AgendaDetail::from(agenda::ResolvedMaintenance {
                index: 0,
                scope: Default::default(),
                disposition,
                planned: Window {
                    start: crate::schedule::Slot::Value(crate::schedule::TimeValue {
                        when: crate::schedule::When::Instant {
                            at: now,
                            zone: crate::schedule::Zone::Offset(0),
                        },
                        certainty: crate::schedule::Certainty::Explicit,
                        evidence: Vec::new(),
                    }),
                    end: Default::default(),
                },
                actual: Window::default(),
                changes: Vec::new(),
                ongoing: None,
                resolved_by: None,
                reports: Vec::new(),
            }),
        };
        let dates = legacy_dates(&[
            item(1, Disposition::Scheduled),
            item(2, Disposition::Completed),
        ]);
        assert_eq!(dates.len(), 1);
        assert_eq!(
            dates[&1],
            vec![now.with_timezone(&chrono::Local).date_naive()]
        );
    }

    // ピークメモリはそれぞれのテストだけを別プロセスで動かし、OS で測る。
    #[test]
    #[ignore = "旧形式の書き出しを変更前と比較する"]
    fn benchmark_legacy_export_buffered() -> Result<()> {
        measure_export(true)
    }

    #[test]
    #[ignore = "旧形式の書き出しを変更前と比較する"]
    fn benchmark_legacy_export_streamed() -> Result<()> {
        measure_export(false)
    }

    fn measure_export(buffered: bool) -> Result<()> {
        use std::sync::{Barrier, Mutex};
        use std::time::Instant;

        let dir = tempfile::tempdir()?;
        let db = dir.path().join("news.db");
        let output = dir.path().join("game_info.jsonl");
        let store = Mutex::new(Store::open(&db)?);
        let conn = rusqlite::Connection::open(&db)?;
        conn.execute(
            "WITH RECURSIVE articles(n) AS (VALUES(1) UNION ALL SELECT n + 1 FROM articles WHERE n < 12000)
             INSERT INTO entries(source_id, channel, external_id, title, first_seen_at, updated_at,
                                 sort_at, body_html, body_text)
             SELECT 'game' || (n % 24), 'news', n, 'お知らせ' || n, n, n, n, ?1, ?1 FROM articles",
            ["ゲームのお知らせです。".repeat(32)],
        )?;
        let gate = Barrier::new(2);
        let now = Utc::now();
        std::thread::scope(|scope| -> Result<()> {
            let list = scope.spawn(|| {
                gate.wait();
                let start = Instant::now();
                let store = store.lock().unwrap();
                let wait = start.elapsed();
                let entries = store.query(&EntryQuery::channel(Channel::News)).unwrap();
                assert!(!entries.is_empty());
                wait
            });
            let start = Instant::now();
            if buffered {
                // 変更前の画像なしの経路。ID 一覧と予定を各 1 回、記事を 1 件ずつ読む。
                let guard = store.lock().unwrap();
                gate.wait();
                let mut statement = conn.prepare(
                    "SELECT id FROM entries WHERE channel = 'news' ORDER BY sort_at DESC",
                )?;
                let ids = statement
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?;
                let entries = ids
                    .iter()
                    .map(|&id| guard.entry(id)?.context("記事が見つかりません"))
                    .collect::<Result<Vec<_>>>()?;
                let _items = guard.agenda(
                    None,
                    now - crate::agenda::LOAD_BEHIND,
                    now + crate::agenda::LOAD_AHEAD,
                )?;
                let mut bytes = Vec::new();
                let mut writer = BufWriter::new(&mut bytes);
                for entry in &entries {
                    let row = LegacyOutput {
                        game: &entry.summary.source_id,
                        time: entry.summary.sort_at.timestamp(),
                        title: &entry.summary.title,
                        body: &entry.body_html,
                        time_range: Vec::new(),
                    };
                    serde_json::to_writer(&mut writer, &row)?;
                    writer.write_all(b"\n")?;
                }
                writer.flush()?;
                drop(writer);
                crate::config::write_atomic(&output, &bytes)?;
                eprintln!("SELECT {} 回 (処理から算出)", ids.len() + 2);
            } else {
                gate.wait();
                Store::open_legacy_reader(&db)?.export_legacy(
                    &output,
                    &Default::default(),
                    now,
                    |_, _| Ok(()),
                )?;
                eprintln!("SELECT 3 回 (予定、画像、記事の処理から算出)");
            }
            let elapsed = start.elapsed();
            let wait = list.join().unwrap();
            let mut digest = Sha256::new();
            let mut count = 0;
            for line in BufReader::new(File::open(&output)?).split(b'\n') {
                digest.update(line?);
                digest.update(b"\n");
                count += 1;
            }
            assert_eq!(count, 12_000);
            eprintln!(
                "書き出し {elapsed:?}、一覧のロック待ち {wait:?}、SHA-256 {}",
                hex::encode(digest.finalize())
            );
            Ok(())
        })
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

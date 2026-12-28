# 開発ガイド

Game News Nexus: ゲームのお知らせを集めて読む Windows と macOS (Apple Silicon) 向けの常駐型デスクトップアプリ (Rust + gpui-kit)。
利用者向けの説明は README.md。ゲームごとの取得の定義は別リポジトリ
[game-news-nexus-config](https://github.com/owayo/game-news-nexus-config) (カタログ) にあり、
アプリは起動後に固定の取得先から取り込む。

## コマンド

ツールは mise で固定している (`mise.toml`)。タスクも mise に定義してある。

| 目的 | コマンド |
| --- | --- |
| 辞書を用意する (ビルドの前に要る) | `mise run dict` (hasami のリリースから `crates/gnn-schedule/dict/ipadic.hsd` を取り、`bundled.json` の大きさと SHA-256 で照らす。2 回目からは照合だけ) |
| ビルド | `mise run build` (`cargo build --workspace`) |
| 起動 | `mise run run` |
| テスト | `mise run test` |
| 書式と Lint | `mise run lint` (`cargo fmt --check` と `cargo clippy -D warnings`) |
| 画面なしで 1 回取得 | `mise run fetch-once` |
| 別リポジトリのカタログを検査 | `mise run catalog-check` (`gnn check ../game-news-nexus-config`) |
| 別リポジトリのカタログを実サイトで試す | `mise run catalog-try` (`gnn try ../game-news-nexus-config [ID ...]`) |
| 取得の定義の JSON Schema を作り直す | `mise run schema` |
| アプリアイコンを書き出す | `mise run icons` (`crates/gnn-app/assets/icons/*.svg` から .ico・.icns・PNG) |
| 配布物に入れるクレートのライセンスの一覧を作り直す | `mise run licenses` (cargo-about。`crates/gnn-app/assets/licenses/THIRD_PARTY_LICENSES.md`)。`mise run licenses -- --check` は古くないかだけを確かめる (CI) |
| 配布物を作る | `mise run installer` (Windows。Inno Setup 6.3 以降)・`mise run dmg` (macOS。`mise run bundle` は .app だけ)。先に `mise run dict` と `mise run release`。出力は `target/dist` |
| 配布物の作り方を確かめる | `mise run test-bundle` (macOS)。`mise run test-installer` は CI 専用 (利用者のスタートメニューとレジストリを書き換える) |
| ワークフローとシェルスクリプトの検査 | `mise run lint-scripts` (actionlint・shellcheck) |
| 依存とツールの更新 | `depup` (Rust と mise の両方)。`depup --mise` は mise だけ。タスクごとに固定したツール (`lint-scripts` の actionlint・shellcheck、`licenses` の cargo-about) は depup が上げないので手で上げる (公開から 14 日以上たった版)。依存を上げたら `mise run licenses` |

手元で動かして確かめるときは、利用者のデータを汚さないよう `GNN_HOME` に作業用ディレクトリを指定する。
画面を出して起動すると (`--fetch-once`・`--quit` は除く)、`GNN_HOME` を指定していても、スタートメニューの
ショートカット (`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Game News Nexus.lnk`) を起動した実行ファイルを
指すよう作り直す (通知のための仕様。`shortcut.rs`)。インストール済みのアプリは次に起動したときに自分を指すよう
戻すが、それまではスタートメニューから開発用のビルドが起動するので、確かめ終えたら行き先を戻す。
画面を操作せずに確かめるための開発用の環境変数 (デバッグビルドだけで効く):
`GNN_DEV_PAGE` (news・agenda・sources・settings)、`GNN_DEV_SOURCE` (ソース画面で選ぶ ID)、
`GNN_DEV_TEST` (選んだカタログのソースをテスト取得)、`GNN_DEV_TAB=yaml` (編集画面を YAML タブで開く)、
`GNN_DEV_CROP_IMAGE` (アイコンの切り抜き画面を開く)。

## 構成と境界

- `crates/gnn-core`: 通信と UI に依存させない。
  - 取得の定義のスキーマ (`source.rs`、書式 2 の YAML)、旧書式 1 (TOML) と変換 (`source_v1.rs`)、
    厳格な YAML の読み書き (`yaml.rs`)
  - カタログ (`catalog.rs`: ファイルごとの取り込みと前の版の維持、カタログの決まり、購読との解決)、
    購読 (`subscription.rs`)、手元のネットワークの判定 (`net.rs`)
  - 設定ファイル (`config.rs`: 置き場所、手元の定義、カタログの控え、書式 1 からの移行、
    一時ファイルに書いてから置き換える `write_atomic`)、
    SQLite ストア (`store.rs`)、ドメインモデル (`entry.rs`)、旧形式 JSONL (`legacy.rs`)、
    新しいソースのひな形 (`templates.rs`)
  - 画像の同一性 (`image_ref.rs`: `url_identity.images` に合う画像の参照の作り方、本文の書き換えと戻し方)
  - 予定の型 (`schedule.rs`、gnn-schedule と共有)、予定の表と表示の状態 (`agenda.rs`: 突き合わせた
    あとの行、今の時刻でのバッジ・今日明日の並び・サイドバーの印・本文の取り直しの判断・旧形式の日付)
- `crates/gnn-fetch`: 取得エンジン (`engine.rs`: prepare → lists (ページ送り) → まとめ → detail → body。まとめは
  通信しない `merge_candidates` (見分けと重複の除去・一覧にない取り直す記事の追加) と `select_candidates` (期間と
  上限の絞り込み) で、単体テストで確かめる)、
  テンプレート (`template.rs`)、HTTP と取得先の制限 (`http.rs`)、カタログの取り込み (`catalog.rs`)、
  本文整形 (`clean.rs`。出力の入れ子は 128 段 (`MAX_DEPTH`) までで、それより深い要素は文字だけにする (再帰でスタックを
  使い切ってプロセスが落ちないため)。本文の形式 `auto` の判定 `has_html_start_tag` もここ)、日時 (`dates.rs`)、画像キャッシュ (`image_cache.rs`: 画像と横の `.meta` (検証子と、書いた
  長さと SHA-256)、照らして読む `read_checked`、条件付きの取得 `fetch_image`)。保存と UI に依存させない。取得結果と
  診断を返すだけで、保存は呼び出し側が行う。
- `crates/gnn-schedule`: 予定の読み取り。hasami の形態素解析と、埋め込んだ IPAdic (`dict/ipadic.hsd` を
  `include_hsd!` で埋め込む) で題名と本文を読み、`gnn_core::schedule::Schedule` を返す (`Extractor::extract`)。
  gnn-core にだけ依存させ、通信・保存・UI に依存させず、今の時刻も読まない (同じ記事と文脈からは同じ結果)。
  段は `document` (HTML の構造・追記の区画・原文への対応) → `temporal` (日時の字句。年は決めない) →
  `clause`・`reading` (形態素から節の対象・動作・否定・予定/条件/推量・修飾節) → `facts` (日時の役割の結び付け) →
  `resolve` (年・相対の日付・地域時刻) → `merge` (記事の中の統合)。記事どうしの突き合わせは `reconcile`
  (日付の索引で引く)。`build.rs` は辞書の大きさと SHA-256 を `dict/bundled.json` と照らすだけで、通信しない。
- `crates/gnn-cli`: `gnn` コマンド (check・try・schema・convert)。カタログのリポジトリの CI も使う。
- `crates/gnn-app`: gpui-kit のアプリ。`services.rs` が tokio ランタイム・ストア・定期取得・
  カタログの取り込み・予定の読み取りの待ち行列・画像の先読みと確かめ直し・画像の取り直しを持ち、画面とは
  `ServiceEvent` (flume) でやり取りする。画面の画像は `http_client.rs` (キャッシュを照らして先に見て、画像の参照は
  ストアの取得 URL で取る。gpui が覚えている失敗を消して読み直させる。`Workspace` の根に置く `WatchedImages` で
  gpui が読めなかった画像を見つける) を通る。画像の取り直しの頼みのまとめ方と上限は `image_recovery.rs` (通信も
  保存もしない待ち行列)。
  画面の共有状態は `state.rs` の `AppState` (予定の表と、状態が変わる時刻を待つ時計も持つ)。
  画面は `ui/`: `workspace.rs` (タイトルバー・サイドバー・ステータスバー・画面の切り替え)、`news.rs` (お知らせの
  一覧)、`agenda.rs` (今日の予定)、`article.rs` (本文。お知らせと今日の予定で共有する `ArticleView`)、
  `sources.rs`・`source_editor.rs` (ソースと手元の定義の編集)、`settings.rs`、`components/` (共通部品)、
  `theme.rs` (配色。テーマは `assets/theme.json`)。ウィンドウの幅による並べ方は `ui::Layout`。
  OS に関わる処理は `autostart.rs` (Windows は Run キー、macOS は `~/Library/LaunchAgents` の plist)・
  `shortcut.rs` (Windows の通知のためのスタートメニューのショートカット)・`tray.rs` (トレイ、macOS は
  メニューバー)・`instance.rs` (ロックファイル + localhost の TCP。2 つ目の起動の `show` と `--quit` の `quit`。
  両 OS 共通)・`macos.rs` (Dock の出し入れ・アプリのメニュー・⌘H など) に置く。
- `tools/dict`: 辞書の取得と照合 (gnn-dict。hasami の `download` を使う)。
- `tools/icons`: アイコンの書き出し (resvg)。元の絵は `crates/gnn-app/assets/icons/app.svg` と
  `tray-template.svg` で、書き出したファイルもコミットする。
- `tools/licenses`: 配布物に入れるクレートのライセンスの一覧を作る (gnn-licenses。`about.rs` が cargo-about と cargo を
  呼んでログを読み、`checks.rs` が結果を確かめ、`render.rs` がひな形に当てはめる)。設定とひな形は `packaging/licenses/`。
- `packaging/`・`scripts/`: 配布物。Windows は Inno Setup のインストーラー (`packaging/windows/game-news-nexus.iss`・
  `scripts/build-installer.ps1`)、macOS は ad-hoc 署名の .app と DMG (`packaging/macos/Info.plist`・
  `scripts/bundle-macos.sh`)。CI は `.github/workflows/ci.yml`、リリースは `release.yml` (Actions から手で実行する)。

## 守ること

- **gpui-kit の API は推測で書かない。** 依存は `gpui-kit` だけ。シグネチャは
  `~/.cargo/registry/src/*/gpui-0.3.*`・`gpui-base-*`・`gpui-component-*` のソースか、
  gpui-kit リポジトリの `skills/gpui-kit` と `examples` で確かめる。
- アイコンは `gpui_kit::assets::IconName` (Lucide 全種) を使う。名前は
  `gpui-kit-assets-*/assets/icons/*.svg` で確かめる (`file-warning` などは改名されている)。
  `gpui_kit::component::IconName` は一部しか持たない。
- `font_semibold()` などは `gpui_kit::component::StyledExt` にある。
- ストア (`Services::with_store`) は UI スレッドで触らない。画面からは `cx.background_executor().spawn`、
  サービスからは `Services::blocking` を通す。
- 終わるときは `Services::shutdown` (`Cleanup` から。`--fetch-once` は取得と予定の読み取りを済ませたあと) が、
  止める合図 (`stop`) を立てて新しい処理を始めず、取得の通信を取り消し、始まっているストアへの書き込みが済むのを
  待ってストアを閉じる (閉じるまで含めて長くても `SHUTDOWN_TIMEOUT`。そのあとのログの書き切りは 1 秒ほどまで)。
  そのため services の runtime の上の処理は `Services::spawn` で始め (受け付けと合図を `admission` で並べ、
  `TaskTracker` に数える)、ループ・通信・順番待ちは合図で抜ける (`Services::unless_stopped`。合図と同時に済んでも
  合図を先に見る)。`runtime.spawn`・`tokio::task::spawn_blocking` を直接使うのは、終わるときに待たないもの (切れても
  害がない画像キャッシュの掃除 (prune)、合図で
  取り消す画面の画像の取得・破損の確認と読み直しの予約 (`http_client.rs`)、`shutdown` 自身の待つ係) だけ。画像の取り直しの
  ループ (`image_recovery_loop`) も `Services::spawn` で始め、合図で抜ける (取り直しの途中なら取り消す)。画面の
  HTTP クライアントは、合図のあとは取り直しも自動の読み直しも頼まず、gpui が読めなかった画像も捨てない。
- サービスからのストアの処理 (`blocking`) は、ロックを取ったあとで合図を見て、合図のあとなら `Stopped` を返して
  始めない (誤りとして記録しない)。合図の前に始めた書き込みは最後まで行う。取り消した取得は保存も取得ログの記録も
  せず (前回の取得の時刻のままなので、次の取得で取り直す)、画面に終わりを知らせない。閉じたあとの `with_store` は
  誤りを返す。競合の順番を決めるテストは、テストだけで効く止め場所 (`services.rs` の `Pause`) を使い、時間で待たない。
- 同じ見た目を複数の画面で作るときは `ui/components/` に部品を置いて使う (ナビの項目・カード・設定の行・
  予定のチップとカード・件数・札など)。
- 色はテーマ (`crates/gnn-app/assets/theme.json`、gpui-kit の ThemeConfig) と `ui::theme::Palette` (カードの面・
  選んだナビ・予定の色) から取り、画面のコードに 16 進の色を書かない。テーマの色の名前は gpui-kit の
  `ThemeConfigColors` の serde の名前 (`link`・`drag.border` など) で、知らない名前は黙って読み飛ばされるので、
  `ui::theme` のテストが照らす。一覧の選択 (`list.active`) と文字の選択 (`selection`) は gpui-kit が透明度を
  20%・30% までに丸めるので半透明で書く。主色 (ローズ。アイコンの #E64969 から) は操作・選択・未読にだけ使い、
  メンテ中・失敗などの状態は `Palette::tone` の色とアイコン・文言で示す (色だけで区別しない)。
- 今日と明日の予定は `AppState::day_list` で読む。サイドバーの件数と予定画面の行を同じ一覧から取り、
  予定表が変わるか次の開始・終了・日付の境界を越えたら作り直す。時計が戻ったときも期限を確認する。
- ソース画面とサイドバーのゲームは `AppState::source_order` の順に `uniform_list` の範囲だけ描く。
  行の位置はソース・カタログ・手元のファイルを入れ替えるまで有効。未読数や取得状況は描画時に読む。
- お知らせと今日の予定の表示状態は `Workspace::sync_visibility` で切り替える。非表示中の一覧・本文の更新は
  `PageLoad` に記録し、戻ったときに最新の条件で読み直す。トレイと通知はページの表示状態に依存させない。
- 本文の整形・強調・画像の分割はバックグラウンドで行う。強調した本文は記事 ID・元の本文・検索語が
  すべて現在の表示と一致するときだけ反映し、読書中の本文の差し替えは保留する。
- 既読・未読の変更は `AppState::set_read` (ストアに書く) か `AppState::read_changed` (ストアで変えたあと) を通し、
  `AppEvent::ReadChanged` ですべての画面 (一覧・本文・今日の予定) に知らせる。記事は本文を出せてから既読にする
  (`ArticleEvent::Opened`)。
- 一覧を読み直しても見ている行を動かさない (`news.rs` は先頭に見えていた記事で位置を保ち、上に入った記事を数える)。
  選択中の記事は表示上限の外にあっても、一覧と同じ条件に合えば追加で読む。削除されたか絞り込みから
  外れたときだけ先頭の記事に戻る。読み込みの失敗では選択を変えない。
  絞っているゲームを使わなくなったら (off にした・成人向けの同意を切って隠した・カタログから消えた。サイドバーに
  出ない)、絞り込みを外す (`NewsPage::drop_unavailable_filter`。隠すソースの記事は絞り込みが残っていても読まない)。
- 日本向けのアプリなので、日時の検証は日本時間 (JST) を基準にする。海外との時差や夏時間だけに関わる機能の追加や
  修正は明示的な依頼があるときに限る。日本時間での日付の繰り上がりや、日程変更後の予定の照合は検証する。
- 日時はタイムゾーンを捨てない。タイムゾーンのない日時はソースの `timezone` (既定 Asia/Tokyo) で読み、
  0 時 0 分 0 秒は日付だけの投稿 (`TimePrecision::Date`) とする。日付だけの投稿の日付は、端末の地域時刻ではなく
  ソースの投稿日時の地域時刻 (`SourceConfig::post_timezone`) で出す (`format::list_time`・`full_time`。端末に直すと
  ソースより西の端末で前の日になる)。
- 投稿日時の時差は書かれたとおりに読む (`dates::parse`)。時刻のすぐ後ろの時差 (`+09:00`・`Z`・`UTC`・
  `GMT+9`・`JST`・括弧の注記) はその時差で読み、地域によって違う名前 (`IST`・`BST`・`PST` など) は推測せずに
  読まない (RFC 2822 の北米の名前は、メールの書き方の日時でだけ読む)。数字だけの日時は桁の数で決める
  (8・12・14 桁は年月日と時刻、10 桁は UNIX 時刻の秒、13 桁はミリ秒、ほかの桁は読まない)。JSON の数値も
  同じ読み方にする (`dates::from_number`)。夏時間の切り替えで欠落・重複する地域時刻は、時刻を決めずに
  日付だけの投稿にする。
- 日付だけの投稿日時は、ソースの地域時刻でその日のうちのいちばん早い時刻 (`entry::start_of_day`) で持つ。
  0 時が欠落する日 (春の切り替えで 0 時が 1 時になる地域) は切り替えのあとの最初の時刻、0 時が 2 回ある日は
  早いほう。0 時を UTC として読むと、西経の地域では日付まで前の日になる。
- フィード (RSS・Atom・RDF・JSON Feed) の日時も `dates::parse` で読む (feed-rs の `Builder::timestamp_parser`
  に渡す)。feed-rs の解釈のままだと、日付だけの値が UTC の 0 時の日時になり、時差のない日時は捨てられる。
  読んだ元の文字列は `published_raw` に残す (一覧の署名に使う)。同じ瞬間を表す日時でも、原文と精度は
  記事ごとに違う。`parse_feed` は日時を読むたびに原文と解析結果を配列に入れ、添字を jiff の日時の秒数に
  して feed-rs に渡す。記事の `published` (なければ `updated`) に残った添字から両方を取り出す。
- フィードは、取得の定義の文字コード (`lists[].request.encoding`) と応答の charset を効かせるため、先に
  文字列に直してから feed-rs に渡す (`feed_bytes`。XML 宣言の文字コードも `UTF-8` に書き換える。生の
  バイト列を渡すと宣言だけが効き、宣言のない Shift_JIS のフィードは一覧ごと失敗する)。応答の文字コードは
  「定義の指定 → 応答の charset → XML 宣言の `encoding` → BOM → UTF-8 → 推定」の順で決める (`http::decode`)。
- 取得する期間 (`AppSettings::max_age_for`) は、記事を消す保存期間 (`retention_days`) までにする。保存期間より
  古い記事を取りに行くと、消しては新着として取り込み直し、そのたびに通知してしまう。
- サービスがストアを読めないとき (取得の状況・保存済みの記事)、空とみなさない。取得の状況を読めない回は取得を
  見送り、保存済みの記事を読めないソースは通信せずに取得の失敗にする (空とみなすと、毎回すべてのソースを全件
  取り直す)。
- 記事の同一性は `(source_id, external_id)`。`external_id` は `id` → `url` → `title` の順に決まる。
  本文の差分で新着扱いにしない。一覧の署名 (`list_signature`。詳細を取り直すかの判断に使う) だけが
  変わったときは、署名を残すだけで更新に数えない。
- フィードの記事の ID に、feed-rs が作る値を使わない (`id_generator` を空にする)。feed-rs は `guid` の
  ない記事に「リンク + 題名」のハッシュを、リンクもない記事には取得のたびに変わる UUID を入れるので、
  そのまま使うと題名が直された記事が重複し、リンクのない記事は毎回増える。
- 記事を見分ける値 (`external_id`) の決め方を変えるときは、保存済みの記事を引き継ぐ移行を入れる
  (`store::find_existing`)。URL に落ちる決め方への移行は、取り込む値が URL そのもので、その値の行がなく、
  今回の一覧に含まれる ID (取得対象外の `keep` も含む) を除いて、同じソースに同じ URL の取得済み記事が
  1 件だけあるときに `external_id` を書き換える (複数あるときは
  決められないので引き継がない)。既読・初めて見た時刻・記事の版は変えない。
- 画像の URL の問い合わせは推測で外さない (署名付きの URL は外すと取れず、`?v=` や日付の `?t=` は中身が
  変わったときの版)。取得のたびに変わる問い合わせ (署名・期限・取得した時刻のキャッシュ破り) は、取得の
  定義の `url_identity.images` (`origin`・`path_prefix`・`ignore_query`) で宣言する。宣言に合う画像は、
  保存のとき (`Store::apply_fetch`) に本文と `image_url` を参照 `https://source-image.invalid/<ソース ID>/<鍵>`
  (`gnn_core::image_ref`) にし、配信元の URL (取得 URL) は記事ごとに `entry_images` に記録する。記事の比較・
  一覧の署名・画像キャッシュの鍵は参照で決め、取りに行くときは記録した取得 URL を使う。参照のまま
  (`.invalid` のホストへ) 外へ取りに行かない。保存済みの値は、記録した取得 URL に戻してから今の決まりで
  直して比べる (宣言を足す・変えるときに、版も既読も変えずに移す)。下書き (`EntryDraft`) は配信元の URL のまま。
- 画像キャッシュの検証子 (ETag・Last-Modified) は DB ではなく画像の横 (`<鍵>.meta`) に置き、画像と一緒に消す。
  画像のファイルの mtime は「最後に配信元で確かめた時刻」(取ってきた・304・同じバイト列の 200 で今にする。読んだ
  だけでは進めない。prune もこれで並べる)。画像を入れ直すときは「meta を消す → 画像 → meta」の順。取りに行く前の
  世代 (`ImageCache::generation`) のあとで入れ直されていたら、遅れて届いた結果で上書き・確認しない (`store_if`)。
  画像を取る処理は `gnn_fetch::image_cache::fetch_image` に寄せる (先読み・確かめ直し・画面で同じクライアントと
  条件)。HTML など画像でない応答はキャッシュに入れない。
- `.meta` には、書いたときの長さと SHA-256 (`Integrity`) も入れる (検証子がなくても書く。前の版の `.meta` は検証子
  だけ)。読むときは `ImageCache::read_checked` で照らす: `Intact` (書いたときのまま)・`Unverified` (照らすものがない =
  これを入れる前の版で書いた画像・`.meta` がない・読めない・形が違う。壊れたとはしない)・`Corrupted` (合わない)・
  `Missing`。ふだんはロックを取らずに読み、読む前後で世代が変わったか合わなければ世代のロックの中で読み直す (画面の
  読み込みを 1 つのロックで並ばせない)。条件付きの取得は `Intact` のときだけで、`Unverified`・`Corrupted` は条件なしで
  取って比べる (304 で延命しない。同じバイト列なら `.meta` を書いて `Intact` にする)。304 のあとも integrity を残す。
  先読みの選び方 (`select_prefetch`) と prune は中身を読まない。
- 画面の HTTP クライアントは、キャッシュを `read_checked` で読む。`Corrupted` は gpui に渡さず `discard_corrupted` で
  捨てて、キャッシュにないときと同じ道で取り直す (旧形式 `https://legacy-image.invalid/...` は取り直せないので捨てずに
  誤りにする)。gpui に返したバイト列の世代と SHA-256 と照らせたか (`Served`) を、今の読み込みの番号で覚える (古い
  `send` が遅れて終わっても書き換えない。取ってきた画像もキャッシュから読み直して照らしたもので覚える)。gpui が読め
  なかった画像は、`Workspace` の根に `image_cache(..)` で置いた `WatchedImages` (`ImageCache::load` で
  `window.use_asset::<ImgResourceLoader>` の結果を見る。読み込みと結果の覚え方は gpui の既定のまま) が見つけ、
  `CachingHttpClient::decode_failed` を呼ぶ (描画の中なのでディスクは触らない)。返したのが `Unverified` なら、鍵ごとに
  起動中 1 回、`discard_unverified` (読んだときの世代と SHA-256 のままなら消す。先読みが同じバイト列を確かめて
  `Intact` にしていれば消さない) で捨て、`ServiceEvent::ImagesDiscarded` で読み直させる (もう消えていても読み直す)。
  `Intact` なのに読めない画像は配信元のバイト列が読めないので取り直さない。ほかのプロセス (`--fetch-once`) と同時に
  入れ直した画像は、まれに捨てて取り直すことがある (プロセスをまたぐロックはない)。
- 画像キャッシュのファイル (画像と `.meta`) は、書き込みごとに名前の違う書きかけ (`<名前>.<PID>.<通し番号>.tmp`)
  に書いて閉じてから置き換える (`PendingFile::replace`)。PID だけの名前にすると、同じ画像を同時に書く処理
  (先読みと画面) が 1 つの書きかけを分け合い、中身が混ざる。書くのにも置き換えるのにも失敗したら書きかけを消す。
  Windows は、置き換える先をほかのプログラム (ウイルス対策の検査など) が開いていると置き換えを断ることがある
  (`ERROR_ACCESS_DENIED`) が、前の画像が残るだけなので待ってやり直さない。
- 画面と先読みの画像の読み書き・照合は `ImageCache::blocking` で同時 4 件まで受け付ける。未取得なら
  `reserve_missing` で鍵ごとに通信を 1 つにまとめ、先行した取得が失敗すれば待っていた側が取り直す。
  一時ファイルは世代のロックを取る前に作り、置き換えの直前に世代を確認する。終了時には `shutdown_io` で
  既に始まった処理を `SHUTDOWN_TIMEOUT` の範囲で待つ。
  書き込みの途中で落ちたり終了で切れたりしても書きかけが残るだけで、`prune` が 1 時間たったものを消す。
- ゲームのアイコンは、端末の日付が変わってから最初の取得で確かめる (`Services::plan_icon`)。購読を反映した
  `icon` の HTTP(S) URL だけを使い、切り抜いた画像は触らない。再起動後も画像の更新時刻で当日の確認が分かる。
  同じ URL の同時取得と失敗後の繰り返しは起動中の `IconChecks` で抑える。手動の再取得はいつでもできる。
- 新着通知 (`app/notifications.rs`) はソース ID ごとにまとめ、先頭の記事のタグを使う。購読を反映した
  アイコンを手元のファイルか `ImageCache::read_checked` から読み、通知ごとに `cache/notification-icons` に
  PNG を作る。Windows は `appLogoOverride`、macOS は `UNNotificationAttachment` で渡す。macOS が添付ファイルを
  移動するので原本は渡さない。画像を用意できないときは gpui の通知を使う。送信直前にも通知設定と購読を確かめる。
- 記事保存後の `FetchFinished` で画面に通知し、取得枠を返してから `Services::schedule_prefetch` で先読みを手配する。
  定期・手動を通して同時 4 枚、通信中を含め 1,024 枚まで引き受ける。未取得を優先し、入り切らない分は次回に回す。
  ソース削除や終了時は待機と通信を取り消し、画像の復旧と `--fetch-once` では画像の処理を待つ。
- `prefetch_targets` は代表画像と本文の画像を順に読み、同じ参照の最初の位置と取得 URL を使う。
  候補が増えても前の画像をすべて調べ直さないよう、鍵からその位置を引く。
- 記事の画像の先読み (`Services::prefetch_images`) は、キャッシュにない画像を先に取り、確かめてから 24 時間たった
  画像 (参照も普通の URL も) を古い順に 32 枚・64 MB まで条件付きで確かめ直す。失敗した確かめ直しはメモリで
  待たせる (`ImageFailure`)。入れた・入れ直した鍵は `ServiceEvent::ImagesCached { available, changed }` で画面へ送る。
- 画面の HTTP クライアントは、参照を記録した取得 URL で取って 401・403・404・410 なら `ReferenceImages::request_recovery`
  でソースの取り直しを頼む (取れなかった URL を添える。通信の失敗・5xx・429 は頼まず、30 秒後・2 分後に読み直す。
  予約には番号を付け、記事を開き直す前の予約は使わない。Retry-After が 10 分より長ければ自動では読み直さない)。
  取り直しは `image_recovery::RecoveryQueue` (2 秒まとめる・画像ごとに 30 分あけて起動中 3 回・ソースごとに完了から
  60 秒・1 時間に 3 回・取得中と取得の失敗の待ち時間は待つ・新しい URL でも取れない画像と新しい URL が見つからない
  画像は `give_up`・新しい URL でも 4xx の画像が 2 件ならソースを 1 時間休む・一覧や詳細の一時的な失敗は
  `retry_later`) を通す。取り直す前に、記録した取得 URL が取れなかった URL と違えばそれで取る。詳細のあるソースは
  画像を持つ記事 (`Store::image_holders`) を `RunInput::recheck_ids` に入れ (上限を超える画像は次の回に回す)、
  記事ごとの取れなかった理由 (`RunOutput::recheck_misses`) で「消えた」と「一時的な失敗」を分ける。
  gpui の画像は `App::remove_asset::<ImgResourceLoader>` で消してから `refresh_windows` で読み直させる。`fetch_asset` は
  gpui が覚えていない URI に呼ばない (読み込みを始めてしまう)。中身が変わった画像は `drop_image` でテクスチャも外す。
  gpui は画面に渡した URI の文字列でアセットを覚え、HTTP クライアントが受け取る URI にはフラグメントがないので、
  画面に渡す画像の URI は `http_client::display_uri`・`display_html` でフラグメントを外す。
- `RunInput::recheck_ids` の記事は、取得する期間 (`max_age_days`) と件数の上限 (`max_items`) によらず読み、一覧に
  見つからなければ保存済みの値 (`KnownItem`) から詳細を取る (一覧を置き換えるソースを除く。その詳細の失敗はソースの
  失敗にしない)。取り直せなかった記事は `RunOutput::recheck_misses` (`NotFound`・`Gone`・`Failed`) で返す。HTTP の
  状態コードは `gnn_fetch::http::http_status` で誤りから取り出す。
  詳細のリクエストに `{{item.id}}` を使い、`{{item.url}}` も一覧の JSON も必要なければ、
  記事の URL が未保存でも外部 ID で詳細を取り直す。
- 詳細の本文のセレクタ (`detail.fields.body`) を書いたのに合わないときは、空文字で保存済みの本文を
  上書きせず、その記事の誤りにする (題名が見つからないときと同じ)。メンテナンス中の配信元が、状態 200 の
  まま本文のないページを返すことがある。詳細の JSON (HTML 内の JSON を含む) でも、指定した本文が
  読めなければその記事の誤りにする。ポインタが明示的に空文字を指すときは本文を空にする。
  本文は一覧にしかなく、一覧外の再取得で本文が得られないときは `body_html: None` で保存済みの本文を保つ。
- `detail.fields.url` は詳細の取得先を基準に解決し、有効な HTTP(S) URL なら記事の URL に使う。
  省略時や解決できないときは一覧の URL を保つ。記事の識別には引き続き一覧の値を使う。
- `next_link` の次のページは、一覧のページの URL を基準に http(s) に解決できなければ次のページなしとして
  止める (`javascript:void(0)` を生の値で取りに行くと、毎回「一部失敗」になる)。
- 詳細のリクエスト (URL・問い合わせ・ヘッダ・本文) に一覧の JSON の差し込み (`{{/pointer}}`) があるソースでは、
  一覧にない記事を保存済みの値から取り直さない。全一覧を読めたら `RecheckMiss::NotFound` を返す。
  一覧や途中のページを読めなければ `RecheckMiss::Failed` を返し、画像の復旧を時間をおいて再試行する。
  詳細を取得して 404・410 だった記事は、ほかの一覧が失敗しても `RecheckMiss::Gone` のままにする。
- **カタログの定義は第三者が書く前提で扱う。** 秘密の値 (`{{secret:...}}`) は使わせず
  (`RunInput::allow_secrets`)、取得は `NetworkPolicy::PublicOnly` で行う。手元の定義も既定は
  `PublicOnly` で、利用者が許したときだけ `Any`。本文の画像は常に `PublicOnly`。
  - 秘密の値を入れたヘッダは、取得の定義に書かれた取得先のホスト (`SourceConfig::request_hosts`) にだけ
    送る。詳細の `{{item.url}}` と次のページの URL は取得先の応答が決めるので、別のホストを指していれば
    送らずに誤りにする (`Engine::send`)。ホストの変わるリダイレクトでも止める (reqwest が落とすのは
    `Authorization`・`Cookie` などの既知のヘッダだけで、独自のヘッダは持ち出される)。そのための
    クライアントは別に持ち、Cookie は 4 つのクライアントで共有する (認証して受け取った Cookie が
    ほかの取得にも届くように)。
  - 秘密の値は、テンプレートの展開 (`template::render`) で、ヘッダに書いた `{{secret:名前}}` の部分だけを置き換える
    (`Scope::secrets`。URL・問い合わせ・本文には渡さない)。展開し終えた文字列から `{{secret:` を探して置き換えない
    (取得先の応答から差し込んだ値の中の参照まで秘密の値になり、取得先へ送ってしまう)。`HttpFetcher` はヘッダを
    そのまま送る。
  - 検査 (`SourceConfig::validate`) は、URL の差し込みを目印に置き換えて読み、スキーム・ホスト・利用者情報への
    差し込みを断る (`https:{{vars.h}}.com` のように `//` を省いても URL の決まりではホストになる)。名前の制御文字
    (手元の定義のファイルの先頭のコメントに入るため。YAML は CR だけでも改行)、`max_age_days` の 36,500 日
    (`MAX_AGE_DAYS`) 超え、`pages.start`・`pages.step` の 1,000,000 (`MAX_PAGE_NUMBER`) 超えも断る。取得のときの
    日時とページ番号の計算も、桁があふれたら panic せずに期間で絞らない・そのページで止める。
- 処理の流れは段 (`prepare → lists → detail → body`) で固定する。任意の処理を並べるステップ列や
  スクリプトは入れない。柔軟さは段の中の機能で足す。
- 書式 2 に機能を足したら、`source.rs` の `LATER_FEATURES` に「使っているかの判定」と「入れたアプリの版」を
  加え、`mise run schema` で JSON Schema を作り直す。カタログの `min_app_version` はこの版以上が要る。
  未知の項目は読まない (`deny_unknown_fields`) ので、古いアプリはそのソースの前の版を使い続ける。
  - 「入れたアプリの版」は、その機能を初めて配るリリースの版 (Release のワークフローが決める `yy.m.連番`。今の
    Cargo.toml の版の次。リリースが月をまたぐなら、出す前に直す)。書式 1 (`source_v1.rs`) の定義は変換すると
    `SCHEMA_2_SINCE` を求めるので、書式 1 では足した機能を読まない (`BodyFormat` は書式 1 用に `html`・`text` だけを持つ)。
  - カタログの定義でその機能を使うのは、その版を出してから。`gnn check` は検査するツールより新しい
    `min_app_version` を断り、カタログの CI は main の gnn-cli で検査するので、リリースまで通らない。JSON Schema
    (カタログの `schema/source.schema.json`) は、アプリの main に入れたらすぐに作り直して出す (`gnn check` が
    生成したものと照らすので、古いままだとカタログの CI が落ちる)。
- 本文の形式 `auto` (`BodyFormat::Auto`。テキストと HTML の記事が同じ項目に混ざる配信元) は、記事ごとに、置換の前の
  本文に HTML の要素の開始タグがあるかで決める (`clean::has_html_start_tag`)。html5ever のトークナイザで読み、
  知っている要素 (`clean::HTML_ELEMENTS`) の開始タグだけを数える (正規表現はコメントや属性の値の中のタグを拾い、
  構文木は `</br>` からも要素を作るので使わない。html5ever の版は scraper にそろえる)。テキストと決めたら
  `text`、HTML と決めたら `html` と同じに扱い、`replace` はどちらにも効く。
- `gnn try` は、渡された ID のうちカタログにないものを取得の前に誤り (終了コード 1) にする。実在する ID だけを
  試して 0 で終わらせない (打ち間違えに気づけない)。
- 取得定義は game-news-nexus-config で管理する。定義を変えたら、隣にクローンした配信用リポジトリを
  `mise run catalog-check` と `mise run catalog-try` (実サイト) で確かめる。
  公開したソースの `id` は変えない (記事と購読が引き継がれなくなる)。
- **成人向けのソース (`adult: true`。FANZA GAMES の版など) は、設定で 18 歳以上と同意したときだけ使う**
  (`AppSettings::adult_consented_at`。`None` なら使わない。画面で入れるたびに確かめ、切ると消す)。
  - 版ごとに別のソース (別の ID) にする。一般向けの版が今の ID を引き継ぎ、成人向けの版に `general_edition` (一般向けの
    版の ID) を書く。組はカタログの定義で決め (`Catalog::editions_and_problems`: 同じグループ・同じ `channel` の成人向けで
    ないソースを 1 対 1 で指す)、合わない組と重なる組の成人向けの版は同意していても使わない (先勝ちにしない)。
  - `catalog::resolve(.., adult)` が切り替える: 同意していなければ成人向けのソースを入れない。同意していれば、組の
    成人向けの版が一般向けの版の位置に入り、一般向けの版の購読を使う (`ResolvedSource::subscription_id`。記事・取得・
    画像は `id()`。on/off やアイコンを変える `AppState::set_enabled` などは購読の ID で書く)。通信の許可
    (`allow_private_network`) は引き継がない。カタログが成人向けなら手元の上書きでも成人向けのまま、手元だけのソースは
    `general_edition` を使えない。成人向けだけのゲームは既定のグループでも off で購読に足す (`adopt_new_entries`。
    初めての取り込みでも、`auto_add_new_games` を入れていても)。
  - 使わない成人向けのソース (`catalog::hidden_adult_sources`。`AppState::hides`) は、一覧・予定だけでなく、記事を
    直接開く操作 (通知・前に開いていた記事。`ArticleView` が閉じる)・通知 (`CycleFinished` で今使っているソースに絞る)・
    テスト取得 (`Services::test_fetch`)・旧形式の書き出しからも隠す。同意を切ったら取得中のものも取り消す
    (`Services::source_removed`)。切るときは保存より先に止める (`Services::set_adult_consent`)。
  - 前の版を使い続けるとき (読めない・より新しいアプリが要る)、新しい版の `Header` が成人向けなら前の版も成人向けに
    する (`CatalogEntry::forced_adult`。控えの `forced_adult` に残す)。控えは読み方の版 (`CATALOG_READER_VERSION`) が
    違えば使わない (成人向けの読み方を変えたら上げる)。
  - 一般向けの版が前に成人向けの版の取得先から取得していた記事は、成人向けの版に `inherit_articles: true` を書くと、
    組を初めて見たときに 1 度だけ移す (`Store::inherit_articles`。`edition_migrations` に残す。起動時とカタログの
    取り込みのあと)。勝手に移さない (本当に一般向けの記事まで隠すため)。
  - `gnn try` は `--adult-consent` がなければ成人向けのソースを試さず、GitHub Actions では成人向けの記事の題名と本文を
    出さない。初めて取得したソース (保存済みの記事がない) の新着は通知しない。
- **カタログに加わったソースは、利用者が選ぶまで勝手に表示・取得しない** (`Catalog::adopt_new_entries`・
  `ConfigStore::initialize_subscriptions`)。
  - 初めてカタログを取り込むとき (使い始め) だけ、設定によらず `default: true` のグループのソースを on にする
    (`Adoption::GroupDefaults`)。済ませたことは購読の `catalog_initialized` に残す。購読のファイルの有無や中身から
    推測しない (初めての起動はカタログの控えがなく、空の購読を先に書く。取り込む前に利用者が足した購読もある)。
    ソースのないカタログ (まだ取り込めていない・どれもこのアプリでは使えない) では済ませたことにしない。
  - そのあと加わったソースは off のまま購読に足す (`Adoption::KeepOff`)。設定の `auto_add_new_games` (既定は
    `false`。画面は「新しいゲームを自動で追加する」。切っているあいだは設定ファイルに書かない) を入れている
    ときだけ、`default: true` のグループのソースを on にする。成人向けだけのゲームは、どの足し方でも off。
  - グループ (`groups.yaml`) を読めていないカタログ (`Catalog::has_groups`) では、on にするかを決める足し方を
    しない (既定で on にするソースを決められない。次に取り込んだときに足す。足していないソースは off)。
  - 印のない前の版の購読は、空でなければ取り込みを済ませたものとして扱う (`Subscriptions::catalog_adopted`。
    決められないときも、選んでいないゲームを on にしない側に倒す)。前の版の購読には印を足さない (購読は
    `deny_unknown_fields` で読むので、足すと前の版のアプリが読めなくなる。取り込めば空でなくなるので、印が
    なくても同じ結果になる)。印を書くのは、このアプリが作った購読と、書式 1 から移した購読 (済ませたものとする)。
  - 足したソースは「見た」ことになり、on/off は利用者が変えたまま残す (設定を変えても、あとから on にしない)。
    off のまま加わったゲームは、ソース画面の「未使用」の絞り込みで探す。
- YAML を書き出すときは `gnn_core::yaml::to_string` を使う (文字列を単一引用符で囲み、正規表現を
  そのまま書ける)。`serde-saphyr` の書き出しをそのまま使うと、`\` を含む文字列が二重引用符になる。
- 設定・購読・手元の定義・カタログの控えには `config::write_atomic`、旧形式の `game_info.jsonl` には
  逐次出力できる共通処理 `config::write_atomic_with` を使う。書き込みごとに
  別の一時ファイル (`.<名前>.<PID>.<通し番号>.tmp`。`create_new` で作る) に書いて sync し、閉じてから置き換える
  (一時ファイルの名前を PID だけで決めない。同じプロセスで同じファイルを同時に書くと一時ファイルを共有する)。
  失敗したら一時ファイルを消し、置き換えたあと、同じファイルの一時ファイルのうち最終更新から 1 時間たったもの
  (落ちたときの残り) を消す (ほかの名前のファイルには触らない。書き出し先は利用者のディレクトリ)。同時に書いたときに
  残るのは成功したどれか 1 つで、順番は約束しない (決めたいときは呼び出し側で並べる。今の呼び出し元は画面のスレッド・
  `shared` のロック・`catalog_lock`・ストアのロックで並んでいる)。Windows が置き換えを断ったとき (`ERROR_ACCESS_DENIED`)
  は待ってやり直さない (呼び出し元は画面のスレッドやロックの中で同期のまま呼ぶ)。電源断のあとに新しい中身が残る
  ことまでは約束しない (ディレクトリは sync しない)。Windows では、開かれているファイルの置き換え (std の rename が
  `MoveFileExW` に断られてやり直す POSIX の置き換え) と重なって、ほかのスレッド・プロセスがその名前で開くと
  見つからない (`NotFound`) ことがあるのを実験で見ている (置き換えが戻った直後に同じスレッドで開く実験では起きな
  かった)。書き込みと重なりうる読み手は、見つからないことを「ない」と決めつけない (今の読み手は、同じプロセスの
  中では書き込みと重ならない)。
- ストアの、読んでから書くトランザクションは `TransactionBehavior::Immediate` で始める (`init`・
  `import_legacy`・`mark_read_matching`・`prune`・`inherit_articles`・`save_analyses` など)。WAL では、
  読み始めたあとに別のプロセス (同時に動く `--fetch-once`) がコミットすると、DEFERRED のままでは
  書き込みへの切り替えが `SQLITE_BUSY_SNAPSHOT` で即座に失敗し、`busy_timeout` が効かない。
  `init` は版が違うときだけ書く。
- YAML を書き出すときは、読み直して同じ値になる形で書く (`yaml::to_string`)。改行だけの文字列・空でない
  最初の行が空白で始まる文字列などは、ブロックで書くと読み直したときに変わるので二重引用符で書く。
- 旧形式 (`game_info.jsonl`) の取り込みは、UTF-8 として読めない行を飛ばして続ける (行をバイト列で読み、
  飛ばした行の番号を残す)。1 行の誤りで取り込み全体を失敗させない。
  書き出し同士は `Services::export_legacy` で直列にし、終了時に待つ。共有ストアのロックは取らず、
  読み取り専用の接続で予定・画像・記事を同じトランザクションから読む。隠すソースを除いた後、
  旧形式から取り込んだ手元の画像だけをキャッシュから JSONL と同じフォルダに写す。本文では相対参照にし、
  取り込み時はファイル名の形式と内容の SHA-256 を照合する。
  同名で内容が異なるファイルは上書きせず、画像の書き出しに失敗したら以前の JSONL を残す。
- 画面の文言とコメントは日本語。README とこのファイルは変更に合わせて更新する。
  カタログの書き方を変えたら game-news-nexus-config の CONTRIBUTING.md も直す。
- コミットは Conventional Commits 形式で、説明 (body) も詳しく書く。

### 予定の読み取り

- 予定は記事から作り直せる派生データ。読み取り結果 (`schedule_analysis`) は記事の版 (`entries.revision`。
  題名・本文・投稿日時が変わったら上がる)・抽出器の識別子 (`gnn_schedule::extractor_id`)・文脈の指紋
  (本文の地域時刻) と一緒に保存し、どれかが違えば読み直す。「未解析」(行なし)・「該当なし」・「失敗」を分ける。
- 読み取りは services の待ち行列で、ストアのロックを外して `spawn_blocking` の中で行う (抽出器はスレッドごとに
  1 つ)。保存は `Store::save_analyses` で記事の版を照合し、既読・`updated_at`・`sort_at`・新着の扱いを変えない。
  予定の表 (`schedule_items`) はソースごとに `gnn_schedule::reconcile` の結果から同じトランザクションで作り直し、
  記事の中身が変わる・消えるとその記事の行を外してソースを作り直し待ち (`schedule_stale_sources`) にする。
- 「メンテ中か」「今日・明日か」は保存せず、`gnn_core::agenda` で今の時刻と表示の地域時刻から計算する
  (時間帯は開始を含み終了を含まない、完了の報告がなければ予定のまま、終了予定を過ぎても完了にしない、日付だけから
  「メンテ中」にしない、終了未定を無期限にしない、所要時間からの終わりは「頃」)。規則を変えたら agenda.rs の
  テストを足す。
- **完了の報告がないまま「続いているかもしれない」として出す状態は、その日のうちだけ** (`agenda::Moment`)。
  終了予定を過ぎた (`Overdue`)・終了未定 (`EndUndecided`)・終わりの記載なし (`EndUnknown`)・実施中の報告
  (`ReportedOngoing`) は、起点 (終了予定・開始・報告の時点) の日のうちだけ出し、表示の地域時刻で日付が変わったら
  (0 時) 過ぎた予定 (`Past`) にする (`Moment::still_open`・`ended_state`。長さの上限の `OPEN_FOR`・`OVERDUE_FOR` は
  残す)。完了を知らせない配信元や、完了の追記を読み取れなかった記事の印を、次の日まで持ち越さないため。
  - 予定の時間帯そのものが次の日にかかっていれば (23:00–翌 02:00)、その終わりまでは予定の時間内 (`InWindow`) のまま。
  - 前の日からのメンテナンスも、今日また実施中と報告されていれば (時刻まで分かる `as_of`)、今日のうちは出す。
    開始の時刻があるときの報告は、この根拠としてだけ使う (状態の種類は時間帯で決める)。
  - 0 時ちょうどの終わりは前の日の終わり (始まり・報告は `>=`、終わりは `>` で今日と比べる。`occupied` の
    終わりだけの時間帯も `終了 - 1 秒`)。日付だけの終わりは、その日が終わったら過ぎた予定 (「過ぎています」としない)。
  - 過ぎた予定にしても結果 (`Disposition::Scheduled`) は変えない。表を引く範囲 (`span`)・本文の取り直し
    (`needs_recheck`)・状態が変わる時刻 (`maintenance_boundaries`)・旧形式の日付は、この区切りで狭めない
    (0 時を過ぎても追記を拾い、延長や実施中の報告が入ればまた出す)。
  - 状態を決める関数には、今の時刻と今日が始まった時刻の組 (`Moment`) を渡す (`Moment::at(now, tz)`・
    `Moment::of(now, days)`。今日・明日の `Days` と同じ地域時刻で作る)。画面の時計 (`state.rs` の
    `spawn_clock`) は、状態が変わる次の時刻と日付の変わり目の早いほうを待つ。
- engine にメンテナンスの意味を持ち込まない。本文の取り直しは services が予定の表から決めた外部 ID を
  `RunInput::recheck_ids` で渡す (期限は `agenda::needs_recheck`)。
- 取得の定義の `timezone` は投稿日時、`schedule.timezone` は本文の日時、`schedule.server_timezone` は
  「サーバー時間」の地域時刻。`schedule` を変えても取り直さず、保存済みの記事を読み直す。
- 記事の ID は解析中の結果・通知・既読取消が保持するため、削除後も別の記事に割り当てない。
  DB の版 6 から `entries.id` に `AUTOINCREMENT` を使う。旧版から移すときは記事の ID を保ち、
  予定・画像・検索索引が同じ記事を指すようにする。
- DB の版 7 への移行時に、保存済みの `body_html` から `body_text` と検索索引 `entries_fts` を作り直す。
  本文と索引の更新、DB の版の変更は同じトランザクションで行う。合成した記事 1 万件の移行は
  `mise exec -- cargo test -p gnn-core measure_search_migration -- --ignored --nocapture` で測れる。
- DB の版 8 では、ソースごとに取得済みの URL と旧形式の題名を調べる部分索引を追加する。
  新規作成時も移行時も `SCHEMA` で作る。版 8 に移行した DB は版 7 までのアプリでは開けない。
- データベースの形を変えたら `store.rs` の `DATABASE_VERSION` (SQLite の `user_version`) を上げ、`migrate`
  (列の有無で足し引きする) と、前の版のデータ入りの移行テストを足す。取得の定義の書式の版 (`source::SCHEMA_VERSION`)
  とは別物。
- `--fetch-once` は取得のあと予定の読み取りもすべて済ませる。
- gnn-schedule の規則 (語の一覧・構文の形・統合の決まり) を変えたら `RULES_VERSION` を上げる (保存済みの結果を
  起動時に読み直す)。
- 予告番組や生放送は「配信」として読み、「今日の予定」に数える。番組や生放送を示す語を手がかりにする。
- 本文の日時の読み取りの決まり (規則の版 4):
  - 規則の版 14 では、`ガチャ開催期間` のような見出しは「開催」の直前の対象で分類する。同じ記事にある販売期間や
    交換期間は別に読む。`※お受け取り可能期間` だけの行は次の日時の見出しにする。完了したメンテナンスの下に
    あっても、その期間をメンテナンスにしない。日付のあとの「正式リリース後」は日付だけの起点として扱う。
    同じ段落の日時が「～」直後で改行されていれば、次の行を期間の終わりとして読む。
    題名が「【終了】」で始まるメンテナンスの実施報告は完了として扱う。事前ダウンロードの開始、
    別の催しの開催、ログイン日数の説明にはメンテナンスの日時を引き継がせない。
  - 時刻だけの値は、同じ見出しの値・同じ段落の直前の単位で決まった日付を引き継ぐ (`▼メンテナンス日時` の
    次の行の `14:00~17:00`)。引き継ぐ日付がなければ投稿日を入れず、決めないままにする。日付だけの値は、
    同じ件の同じ日の時刻のある値で詳しくする。
  - 助詞でつないだ範囲 (`終了時間を17:00から19:00に延長`・`実施日を11月10日から11月12日に変更`) は、
    1 つの時間帯にせず、前を変更の前・後を変更の後として読む (`Change::Extended`・`Rescheduled`)。
  - 対象の名詞を修飾する時刻 (`17:00終了予定のメンテナンスを19:00まで延長`) は述語の時ではなく、延長する
    前の終わりとして読む。新しい終わりが書かれていなければ、延長する前の終わりだけを持つ。
  - 延期は、延期を述べた記述そのものか、それより後に書かれた記述に時間帯があるときだけ「予定どおり」に
    戻す。延期を述べる前に書かれた時間帯・助詞のない時間帯・題名の日時は、延期したもとの予定。
  - 「実施の可能性のある日程」の下の日時は、実施が決まっていないので予定にしない (予備日と同じ。
    記録 `possible_schedule` に残す)。確定した日程は別の見出しの下にあるので、そちらを予定にする。
  - 時の書かれていない名詞句の言及からは予定を作らない (`…14:00頃 ~ 次回メンテナンス開始まで` のように、
    ほかの予定の境目として参照しているだけのことがある)。題名の言及と、時のある言及は今までどおり。
  - 時の項目名 (`日時` `期間` `期限`) は、見た目をそろえるために中に空白を入れることがある (`日 時：`)。
    空白を取り除いて項目名として読み、末尾の `時` を「メンテナンス時」のような前後の参照と
    取り違えない (`開始時` `終了時` は項目名ではないので参照のまま)。項目名に対象の語がなくても、
    題名がメンテナンスなら時間帯として読む。
  - 後ろの行の時を指す前置きの文 (`下記の日程にて、メンテナンスを実施いたします。`・`以下の期間で、イベントを
    開催いたします。`) の次の日時だけの行 (`11月12日(木)14:00 ~ 18:00終了予定`) は、項目名がなくても、その文の
    対象の時として項目名の値の行と同じく読む (規則の版 11。`facts::Lead`)。
    - 前置きにするのは、時を指す語 (`以下の日時` `下記日程` `次の日程` `以下のとおり`。`以下の予定` `以下の内容` は
      除く。`lexicon::cataphoric_role`) が、言い切った主節の述語に係る文だけ (条件・可能性・依頼・否定・従属節と、
      延長・延期・変更・中止の文は除く)。時を指す語のない文 (`メンテナンスを実施いたします。`) の次の行は、
      何の時かが書かれていないので結び付けない。
    - 値の行は、空行だけを挟んで続く同じ区画・同じ見出しの下の行で、日時で始まり `。` を含まず、日時を除いた
      残りが値に添える語 (`終了予定` `(予定)` `頃` など。`lexicon::value_rest_role`) だけのもの。見出しの値・
      「項目名:値」・表のセル・一部だけの取り消し線の行は除く。値の行に挨拶がつながった単位は、値の行だけを読む。
    - 受け持つのは 1 つの予定まで (日時の行を 1 つ。メンテナンスは日付だけの行の次の時刻の行まで)。時刻だけの
      値の日付は、前置きの節に書いた日付 (か前の日付だけの値の行) だけを使い、なければ読まない (同じ文の
      ほかの節の日付・投稿日を入れない)。予告の前置き (`実施いたします`) の値は予定の時にする。
  - HTML の見出しの要素 (`<h1>`〜`<h6>`) は、同じか深い段の HTML の見出しの下に入れない (規則の版 12。
    `document::structure`)。記号の見出しの入れ子 (記号の種類ごと) はその後に今までどおり作る。段ごとに記号を
    使い分けるページ (`<h3>●…</h3>` の下に `<h4>▼…</h4>`) で、次の節が前の節の深い見出しの下に入り、その見出しの
    種類と名前を引き継いでいた。同じ段でも、見出しの全体が時の項目名だけ (`<h2>開催期間</h2>` `<h2>【提供期間】</h2>`。
    `document::is_bare_time_label`) なら前の見出しの下に入れる (節の名前と同じ段で書くページがある)。段で
    外側の見出しの意味を深い段へ広く引き継がせる入れ子 (段だけで入れ子を作る) は、ガチャの名前が文の断片になる
    などの退行が出たので入れていない。
  - 段落の先頭の項目 (`<p>・★6実装記念ガチャ<br>内容:…<br>12/10(木)メンテナンス後~12/24(木) 14:00まで</p>`) の
    あとに、説明の行 (日時・項目・時の項目名を含まない) だけを挟んで日時の範囲 1 つだけの値の行が続くときは、
    その範囲を項目の名前と種類の期間として読む (規則の版 12。`facts::block_item_sense`)。項目の名前が期間の種類の
    名詞でなければ読まない。名前は先頭の項目の記号だけを外す。
  - 本文の見出しの末尾の、書き足した日の注記 (`…が登場!(追加情報:11/19)` `(追記:11/19)`) の日時は読まない
    (規則の版 12。`facts::annotation_start`)。注記の中が日時だけで、前に見出しの文があるときだけ。括弧に入れた
    期間の項目名 (`(開催期間:11/30まで)`) は注記ではない。読むと日時だけの見出しになり、下の見出しがその日に
    始まる期間になっていた。
  - `12/10(木)以降に開催されるイベントより、…改修いたしました` `12/10(木)以降の開催イベントのガチャ排出キャラ` の
    ような、「以降」で対象の範囲を決める条件からも、その日に始まる期間ができる (まだ直していない)。直すなら
    reading で、日時が名前のない総称の名詞を限定する形を記録し、facts の節と値の行の両方から除く。
  - 本文の述語のない名詞句 (見出し・項目) で、ほかの対象 (お詫び・補填・受け取り) の名詞を `の` で修飾する
    メンテナンスの名詞 (`PC版メンテナンス延長のお詫び` `11/12 緊急メンテナンスのお詫び`) は、その対象の説明で、
    メンテナンスの記述にしない (規則の版 13。`reading::owner_kind` が修飾の先をたどり、`Reading::owner` に残す)。
    - 読むと、完了のお知らせのお詫びの見出しから対象の名前の付いた「延長中」のメンテナンスができ、補填だけの
      記事からその日のメンテナンスの予定ができていた (ありもしない予定)。
    - 名詞に係る日付はメンテナンスの日なので、読んだことにして、お詫びの期間の時にもしない。
    - 延長に触れていれば (題名がメンテナンスの記事だけ)、延長があったことだけを言及 (`MaintFact::mention`。状態も
      時も持たない) として残す。対象の名前は、同じ対象のメンテナンスの記述がほかにあるときだけ効き、なければ
      対象のない言及にする (`merge::demote_lone_mentions`)。言及だけの対象を 1 件にすると、対象のない記述の
      開始を借りた「予定どおり・終わりの記載なし」のメンテナンスになる。
    - 題名は記事の主題なので今までどおり読む。修飾の先が対象の分からない名詞 (`…のお知らせ`)・時の名詞
      (`メンテナンスの終了予定`) のときも今までどおり。
    - 1 つの文で、対象の違う 2 つのメンテナンスの完了を述べる書き方 (`…緊急メンテナンス、およびPC版にて
      延長しておりましたメンテナンスは 19:30 に完了`) は、対象のない 1 件の完了として読む (まだ分けていない。
      `PC版で作業に時間を要しているため、メンテナンスを延長いたします` の対象も読めていない)。
- gnn-schedule のテストは埋め込んだ実際の辞書で行う。作文の例は実際の記事の文を写さず、書き方をまねて作る。
- 予定の型の意味 (`gnn_core::schedule`):
  - `Maintenance::planned`・`Period::window` は、すべての延長・日程変更を反映した最後の時間帯。変更の前と後は
    `Change` に持つ (`Extended { from, end }`・`Rescheduled { from, to }`)。
  - 1 件のメンテナンスの対象 (`Scope::Named`) は 1 つ。複数の対象は対象ごとの件に分け、まとめるのは画面だけ。
  - 「実施中」の報告は `Maintenance::ongoing` (`as_of` はいつの時点の報告か)。開始の時刻に入れない。抽出器は、
    「実施中」の記述 (実施しております・継続・延長・終了していません・現在の〜メンテナンス) のうち、いちばん新しい
    区画のものを採る。`as_of` は追記の印の日時 (時刻があれば `Instant`、日付だけなら `When::Date`、どちらも
    `Explicit`)、なければ投稿日時、なければ `first_seen_at` (どちらも `Inferred`)。結果が `Scheduled` で、時点が
    開始より後のときだけ付ける。
  - `Extended::from` は、書かれた始まり → 延長より前の記述の予定の終わり (`Inferred`) → 前の延長の終わり →
    `Unspecified` の順に決める。延長は区画ごとに 1 つ。`Rescheduled` は変更の前を古い順に並べ、`to` は次の変更の前
    (最後は今の予定)。
  - 突き合わせ (`reconcile`) は、名前のない報告をどの対象の件にも、名前のある報告を同じ名前の件にだけ当てる。
    記事を古い順に処理し、日程変更を取り込んだ予告は変更後の日時で後続の報告と突き合わせる。
    開始時刻が分かるものは UTC の瞬間で照合する。開始が日付だけのものを含むときは現地の暦日を使う。
    開始が同じ候補は、同じメンテナンスを対象ごとに分けた件なのでまとめて写す。候補の開始がばらけて同じ
    メンテナンスと決められないときだけ、対象の名前があるかが揃う候補に絞る。
    `Resolved::ongoing` は、予告と結び付けた報告のうち `as_of` がいちばん新しいもの。
- 実施中の報告からは、結果が予定どおりで開始の時刻がないときだけ、時刻まで分かる `as_of` から「メンテ中」にする
  (終わりが未定・記載なしなら報告の日のうち。長くても `OPEN_FOR`)。日付だけの `as_of` からは「メンテ中」にしない。
  表を引く範囲 (`span`)・本文の取り直し (`needs_recheck`)・今日明日の並び・サイドバーの印・旧形式の日付も `as_of` を
  使う。過ぎた予定になった、開始の時刻のない実施中の報告のバッジは、報告の時点を出す (「メンテ 終了未定」とだけ
  出すと、まだ続いているように読める)。
- 延長は `from → end`、日程変更は変更ごとの `from → to` を並べて出す。今日・明日は変更の後の時間帯で決める。
- 予告に取り込んだ報告の件は、記事の番号と件の位置 (`agenda::ReportRef`) で `ResolvedMaintenance::reports`
  に残し (`reconcile::fold` が、予告の件に何かを写した報告だけを入れる)、「今日の予定」はその件だけを
  出さない。報告した記事の番号だけで決めると、報告の記事のほかの件 (完了の報告に書かれた次回の
  メンテナンス) まで消える。前の形の行 (`reports` のない JSON) も serde の既定値で読む。
- 「今日の予定」の画面の並べ方は `Agenda::day_entries` (規則を変えたら agenda.rs のテストを足す): メンテナンスは
  その日に時間帯が重なるもの (今日は、予定の時間内・実施中の報告・終了未定・終了予定を過ぎた・決められないものを
  「今確かめたい」(`DayGroup::Now`) に)、期間は数える種類の節目がその日にあるもの。日付だけは `DateOnly`、
  完了・中止・延期・時刻を過ぎたメンテナンスは `Finished` (件数に数えない)。同じ記事の対象だけが違うメンテナンスは
  1 件にまとめる。サイドバーの件数は `Agenda::today_count`。
- お知らせの一覧を予定で絞る条件は `agenda::ScheduleFilter` (`Agenda::filter_entries`。規則を変えたら agenda.rs の
  テストを足す): 「関係」は `day_entries` に出るもの、「始まる」はメンテナンスの開始 (中止・延期を除く) と期間の始まり、
  「終わる」はまだ終わっていないもの (メンテナンスは完了・中止・延期の報告がなく `Past` でない。期間は過ぎていない
  終わりの節目)。期間は `counts_for_agenda` の種類だけ。期間の終わりの時刻も状態が変わる時刻 (`boundaries`) に入れる。
  一覧は絞った記事の ID で引き (件数の上限なし)、絞っているときは予定のまとまりに分けない。
- バッジは、同じ記事で同じ時間帯・同じ状態の、対象だけが違うメンテナンスを 1 つにまとめる (3 つ以上は「PC版ほか 2 件」、
  ツールチップに全部の名前)。状態が違うものはまとめない。
- お知らせ一覧の種類ラベルは、記事の要約を取得するときに保存済みの期間の種類を読む。今日・明日の時刻付きバッジを優先する。
- `AgendaDetail` の 2 つのバリアントは `Box` (clippy の `large_enum_variant` 対策)。組み立ては `AgendaDetail::from(..)`。
  `schedule_items.payload` は中身の構造体の JSON そのままで、足した項目は serde の既定値で前の形も読む。
- 日時は決められないときに推測しない (`Disposition::Unresolved`・`Note`)。曜日で年を動かさない、24:59 は翌日 0:59、
  終わりが始まりより前なら終わりを決めない、夏時間の重複・欠落は決めない、日付だけは `When::Date`。
  範囲の両端に時刻があればそれぞれの地域時刻から UTC に直して前後を比べ、日付だけの値を含めば暦日で比べる。
  年の書かれていない終わりは、年を推測すると始まりから半年 (`MAX_INFERRED_END_SPAN`) より先になるときは
  決めない (`11月12日(木)14:00 ~ 11月1日(日)17:00` のような書き誤りで、約 1 年のメンテナンスにしない)。
  違う記述から集めた始まりと終わりが明らかに前後するときも、終わりを決めない (`merge::drop_reversed_end`。
  追記が積み上がった記事で、別の追記の日時を組み合わせてしまうことがある。1 日の差は地域時刻の境目のことも
  あるので前後とみなさない)。
- 抽出の評価は `cargo run -p gnn-schedule --release --example evaluate -- <nexus.db> --gold <正解.json>`。
  DB と正解はリポジトリに入れない。正解の `scope` は対象 1 つの名前 (複数の対象は対象ごとに 1 件)、`ongoing` は
  実施中の時点。
- hasami は最新のリリースのタグに固定する。上げるときは Cargo.toml の `tag`・Cargo.lock・
  `crates/gnn-schedule/dict/bundled.json` (リリースの `dictionaries-<版>.json` の `ipadic` の項目) をそろえ、
  `crates/gnn-app/assets/licenses/` の `LICENSE-IPADIC`・`THIRD_PARTY_LICENSES-HASAMI.md` も同じリリースのものにして、
  `mise run licenses` で一覧を作り直す (hasami の `LICENSE`・`LICENSE-APACHE-2.0`・文分割の例外表の NOTICE は一覧に
  入る。変わっていれば `packaging/licenses/about.toml` の hasami の SHA-256 を直す)。hasami の API は、Cargo.lock の
  commit の checkout (`~/.cargo/git/checkouts/hasami-*/<短い ID>`) で確かめる。抽出器の識別子の hasami の版は
  bundled.json の `hasami_tag` から取るので、gnn-schedule のテスト (`bundled_dictionary_comes_from_the_pinned_hasami_release`)
  が bundled.json と Cargo.lock の tag が同じかを照らす。
- gnn-cli を gnn-schedule に依存させない (カタログのリポジトリの CI が、辞書なしで `cargo install` する)。gnn-core・
  gnn-fetch にも hasami を入れない (形態素解析を使わない。入れると gnn-cli の `cargo install` が git の依存を取ってビルドする)。

### OS ごとの処理

- OS で分ける処理は `cfg(windows)` / `cfg(target_os = "macos")` で分け、ほかの OS の動きを変えない。
  OS で違う文言は定数にして各モジュールに置く (`autostart::SETTING_LABEL`、`tray::CLOSE_TO_TRAY_LABEL`・
  `tray::START_IN_TRAY_LABEL`、常駐する場所の呼び名の `tray::resident_place!()`、`shortcut::NOTIFY_SETTING_LABEL`、
  `ui::actions::REFRESH_TOOLTIP`)。
- Ctrl (macOS は ⌘) のキーは `ui/mod.rs` の `secondary!("r")` で書く。旧版の gpui-pre では `KeyBinding::new` に
  `"secondary-r"` を渡すと起動時に panic した (0.3.11 で見つけ、0.3.14 でも OS を渡さないと読めないことを確かめた)。
- ウィンドウを閉じる操作 (閉じるボタン・Ctrl+W・メニューの「閉じる」) は、`app::close_main_window` と
  `on_window_should_close` で同じ規則にする (「ウィンドウを閉じても残る」を切っていれば終了する)。
- `--hidden` の 2 つ目の起動は、起動中のアプリにウィンドウを出させずに終わる (`instance::ask_primary_to_show` を
  呼ばない)。
- `--quit` は起動中のアプリ (ロックを持つ最初の起動) に `quit` を送り、受けた側はトレイの「終了」と同じく
  `ServiceEvent::Quit` → `Cleanup` (`Services::shutdown`) で終わる。送った側は、Windows はプロセスが終わるまで
  (ロックを離してからプロセスが終わるため)、macOS はロックが外れるまで待つ (合わせて最大 30 秒、
  `instance::QUIT_TIMEOUT`)。受けた側の後始末は長くても `SHUTDOWN_TIMEOUT` (3 秒) とログの書き切り (1 秒ほど) なので、
  `QUIT_TIMEOUT` とインストーラーの待ち (10 秒) に収める。ロックファイル・データの
  ディレクトリ・ログを作らない (アンインストーラーは、一度も起動していないアプリにも呼ぶ)。終わらせるのは同じ
  実行ファイルで起動したアプリだけ (インストーラーが、同じデータの場所を使う開発中のビルドを終わらせないため)。
  終了コードは 0 (終わった・起動していなかった)・1 (伝えられない・終わらない・別の実行ファイル)・2 (引数の誤り)。
  `--hidden`・`--fetch-once`・`--quit` は一緒に使えない。`--fetch-once` はロックを取らないので、`--quit` は届かない。
  macOS の Dock・Finder・`open` からは 2 つ目のプロセスが起動しないので届かない (端末から .app の中の実行ファイルを
  起動する)。
- 2 つ目の起動との約束 (`instance.rs`): 最初の起動はポートのファイルに連絡先 (版・ポート・PID・実行ファイル・起動ごとの
  合言葉) を書き、依頼は「<種類> <合言葉>」、応答は「ok <PID>」。合言葉の合わない依頼には答えず、1 行の読み書きには
  期限を付ける。書き方を変えたら `PORT_FILE_VERSION` を上げる。終わり始めた後 (`quit` を受けたときだけでなく、
  トレイの「終了」・Ctrl+Q・残さない設定でウィンドウを閉じる・macOS の Dock の「終了」など、どの経路でも。
  `instance::Quitting`。app.rs の `quit` と `Cleanup` が立てる) は `show` に答えない (答えると、終わる途中のこちらは
  ウィンドウを出せず、2 つ目の起動も終わって、どちらも残らない)。答えをもらえなかった 2 つ目の起動は、最初の起動が
  終わってロックが外れるのを最大 10 秒 (`instance::TAKEOVER_TIMEOUT`) 待って最初の起動になる
  (`instance::acquire_when_released`。main.rs)。終了の操作は `cx.quit()` を直接呼ばずに app.rs の `quit` を通す。
  最初の起動はロックを離さずに終わり (OS が外す)、`--quit` はロックが外れたらプロセスが終わったとみなす。
- macOS は終了が `application().run(..)` から戻らずに exit() する。終わるときの後始末は app.rs の `Cleanup` に
  足す (macOS は `on_app_quit` から呼ぶ)。`on_app_quit` が返す future は gpui が 200ms しか待たないので、待つのは
  同期の部分で行う (`applicationWillTerminate` の中なので、`SHUTDOWN_TIMEOUT` より長く止めない)。待つ相手に
  メインスレッドを要る処理 (画面の更新) を入れない。
- macOS の Dock は、メインウィンドウを出すときに Regular、閉じたら Accessory にする (`macos.rs`)。メニューバーの
  アイコンは `tray-template.png` (黒と透明、36px = 18pt) をテンプレート画像として使う。
- トレイの未読数はウィンドウを閉じている間も `app.rs` で `AppState::unread_total(Channel::News)` を監視する。
  Windows は `tray.png` に数字を重ねる (100 件以上は「99+」)。macOS はテンプレート画像の横に
  `set_title` で実数を出す。0 件では数字を消す。ツールチップには取得中も実数を出す。
- キーやメニューの操作のハンドラ (`cx.on_action`) の中では、そのウィンドウを `update` できない (gpui が取り出して
  いる)。ウィンドウを触るときは `cx.defer` で後から行う (`macos.rs` の `with_active_window`)。
- macOS 向けのビルドは Mac で行う。Windows からの `cargo check --target aarch64-apple-darwin` は、C のコードを含む
  依存 (aws-lc-sys・libsqlite3-sys) や GPUI のシェーダーの生成に macOS のビルド環境が必要になる。

### 配布物とリリース

- アプリの更新確認は `gnn_fetch::app_update` が GitHub Releases の `releases/latest` から正式版のタグを読み、
  実行中の版と数値で比べる。画面を使う起動だけで、起動時・24 時間ごと・設定からの手動操作で確認する。
  アプリの更新確認と OS 通知は新着記事の通知設定にかかわらず行う。最後に通知した版はデータの
  `notified-version` に保存し、再起動後の再通知を防ぐ。

- アプリの ID は変えない。macOS の bundle id・インストーラーの AppId・Windows の AppUserModelID (`shortcut.rs` の
  `APP_ID`) は、どれも `io.github.owayo.game-news-nexus`。ショートカットの名前・AppUserModelID・自動起動の登録名
  (`shortcut.rs`・`autostart.rs`) は `packaging/windows/game-news-nexus.iss` と、LaunchAgent の `LABEL` とアプリ名は
  `packaging/macos/Info.plist` と同じ値にする (`mise run installer`・`mise run bundle` が照らして、違えば止まる)。
  アプリは、スタートメニューのショートカットの行き先か AppUserModelID が違えば作り直す (違う ID では通知が出ない)。
- インストーラーは、更新でファイルを入れ替える前 (`PrepareToInstall`。Restart Manager が使用中のファイルを調べる前) と
  アンインストールの前に、入っている実行ファイルの `--quit` で通常の終了を頼み、プロセスが消えるのを待つ (動いている
  プロセスと同じ実行ファイルなので、頼み方は必ず通じる)。終わらなければ今までの方法 (更新は Restart Manager、
  アンインストールは taskkill) に戻す。画面を出しているときは先に確かめ、黙っているときは確かめない。
  インストーラーの検査 (`scripts/test-installer-windows.ps1`) が入れるアプリの代わりは `scripts/test-installer-fixture.cs`
  (csc.exe で作る) で、`--quit` の約束 (終了コード・終わるまで待つ) をまねる。約束を変えたら代わりも合わせる。
- Windows の実行ファイルの版の情報 (VERSIONINFO) は `assets/app.rc` に書き、版の数は build.rs が Cargo.toml の版から
  `version.rh` に書き出す。
- macOS の Info.plist に `LSUIElement`・`LSBackgroundOnly`・`NSSupportsAutomaticTermination` を入れない (Dock の表示は
  macos.rs が切り替える)。Info.plist を実行ファイルに埋め込まない (リンカの `-sectcreate __TEXT __info_plist` や
  embed_plist。.app の外で起動したときに通知の初期化で落ちる)。どちらも `mise run bundle` が断る。
- リリースのワークフローは、タグを `refs/tags/<タグ>` で checkout する (名前だけで指すと、同じ名前の
  ブランチがあればブランチを選ぶ)。
- リリースは `ci.yml` が通ったコミットからだけ出す (`prepare-release` の「Check CI on this commit」。この
  ワークフローはテストも clippy も回さない)。コードではなく GitHub の都合で緑にならないとき (ランナーが
  確保されない・Actions の障害) だけ `skip_ci_check` で関門を外し、同じ中身で `ci.yml` が通っていることを
  人が確かめてから出す (外した回は実行の記録に警告が残る)。落ちている CI を外すために使わない。
- `mise run bundle` の `--app` は `.app` で終わるパスだけを受け、既にあるものは `Contents/Info.plist` の
  CFBundleIdentifier がアプリの ID のときだけ消す (任意のフォルダを渡すと、署名の確認まで通ったあとで
  中身を消してしまう)。
- 版は Release のワークフローが決めて `Cargo.toml` と `Cargo.lock` に書く (日本時間の `yy.m.連番`、連番は月ごとに
  100 から)。手で上げない。
- Windows の配布物は C ランタイムを静的にリンクする (`.cargo/config.toml` の `+crt-static`)。既定の MSVC のビルドは
  VCRUNTIME140.dll を使い、入っていない PC で起動できない (`mise run installer` が断る)。
- 配布物には `LICENSE` と `crates/gnn-app/assets/licenses/` をそのまま入れる。実行ファイルに組み込んだ Rust のクレートの
  ライセンスの一覧 (`THIRD_PARTY_LICENSES.md`) は `mise run licenses` が cargo-about で作ってコミットする (手で直さない)。
  依存か `packaging/licenses/` を変えたら作り直す (CI の `mise run licenses -- --check` が古さを確かめる)。ここに手で
  置くのは、クレートのライセンスで表せない第三者のもの (埋め込む IPAdic の辞書など) だけ。
- 一覧は gnn-app の依存のうち、配る 2 つのターゲット (`about.toml` の `targets`) で実行ファイルに入るもの
  (build-dependencies・dev-dependencies を除く) を 1 つのファイルにまとめる。配るターゲットを足したら `targets` も足す。
  自分のクレートは `publish = false` で一覧から外す (ワークスペースにクレートを足したら付ける)。
- 使ってよいライセンスは `packaging/licenses/about.toml` の `accepted` (先に書いたものを選ぶ。MIT が先頭)。足すときは
  配布物で守る条件を確かめる。特定のクレートにだけ許すものは、そのクレートの `accepted` に書く (hasami の NAIST-2003 など)。
- 一覧の「ライセンスごとのクレートの数」は、異なるクレートの数で数える (`render::recount_overview`)。
  cargo-about の `overview` の数は本文ごとの使用元の数で、1 つのクレートが同じライセンスの本文を 2 つ持つ
  (選ばなかったライセンスの本文を `clarify` で足したときなど) と 2 回数える。
- cargo-about は、判別できないファイルや選んだライセンスに合わないファイルも黙って落とす。gnn-licenses は、
  クレートの**直下と下の階層の**ライセンスらしいファイル (名前の語が `LICEN`・`UNLICEN`・`COPYING`・`COPYRIGHT`・
  `NOTICE` で始まるもの、`THIRD…PARTY` を含むもの、`LICENSES` などのフォルダの中のもの。直下の tests・benches・
  examples は実行ファイルに入らないので見ない) を全部数え、1 つずつ次のどれかに決める。
  - 実行ファイルに入るコードやデータの表示 → `about.toml` の `clarify` の `files` (または `git`) に SHA-256 付きで
    書いて一覧に入れる (normpath・parking の `LICENSE-THIRD-PARTY`、Rust 標準ライブラリから写したコードの表示が
    ある utf8_iter の `COPYRIGHT` など)。実行ファイルに入るかは、そのクレートのソースと README で確かめる。
  - 選ばなかったライセンスの本文 → `alternatives` が機械的に見分ける (次の項)。
  - どちらでもない → `allowlist.toml` の `unlisted-file` に、確かめた理由と中身を縛るものを書く。推測で
    「入らない」と書かず、そのファイルの中身とクレートのソースで確かめる。
- `unlisted-file` は、`checksums` (改行を LF にそろえた本文の SHA-256) か `copy` (同じ中身を入れている配布物の
  ファイルの、リポジトリからの相対パス) のどちらか 1 つで中身を縛る。ふだんは `checksums` で、中身が変わったら
  理由を確かめ直す。配布物に写しを入れているもの (hasami の `THIRD_PARTY_LICENSES.md` と
  `crates/gnn-app/assets/licenses/THIRD_PARTY_LICENSES-HASAMI.md`) だけ `copy` にして、写しとずれたら止める。
- 選ばなかったライセンス (MIT を選んだときの Apache-2.0 など) の本文は `tools/licenses/src/alternatives.rs` が
  見分ける。似ているだけでは見分けない (Apache-2.0 の本文の後ろに「Portions Copyright …」を足しても、語の 2-gram の
  Dice 係数は 0.99 を超える)。SPDX の標準の文面と語の並びで比べ、標準の文面に足された語句が、どれも「そのクレートの
  一覧に載る本文」か「その標準の文面そのもの」にあるときだけ、選ばなかったライセンスの本文とみなす (標準の文面から
  消した部分は問わない)。標準の文面そのものを認めるのは、ライセンス自身の言い回しの繰り返し (題名に添えた
  `ISC License (ISC)` の識別子、`http://www.apache.org/licenses/` と書くところの
  `https://www.apache.org/licenses/LICENSE-2.0`) を通すためで、名前と年を伴う著作権表示は通らない。
  通らなかったものは `clarify` か `unlisted-file` で決める。
- 選んだライセンスの本文に著作権表示がなく、式のほかのライセンスの本文にだけあるときは、著作権表示が載るほうを
  選ぶ (adler2 は `LICENSE-0BSD` の 0BSD、tinyvec は `LICENSE-ZLIB.md` の Zlib。どちらも MIT より条件が軽い)。
  選べるものがなければ、著作権表示のファイルを選んだライセンスの本文として `clarify` に足す (rustix の
  `COPYRIGHT`、siphasher の `COPYING`、unicode-bidi の `COPYRIGHT`・`AUTHORS`)。
- cargo-about は本文のファイルを拾えないと、黙って SPDX の標準の文面に置き換える。原文があれば `about.toml` の `clarify`
  (パッケージの中は `files`、公開時のコミットのリポジトリは `git`。SHA-256 は `cargo about clarify` で計算する) で
  指定し、どこにもないことを確かめたときだけ `allowlist.toml` の `standard-text` に理由を書く。Cargo.toml の authors を
  著作権表示の代わりにしない。直下の NOTICE と下の階層のライセンスのファイルは、実行ファイルに入るなら `clarify` の
  `files` に、入らないなら `allowlist.toml` の `unlisted-file` に理由を書く。cargo-about の workaround は使わない (当たら
  なくても debug のログしか出ない)。`max-depth = 1` を外さない (頭にライセンスの文があるソースファイルが本文に丸ごと入る)。
- cargo-about の版は mise.toml の `licenses` のタスクの `tools` で固定する (depup は上げない。gnn-licenses が使った版と
  照らす)。上げたら `mise run licenses` で作り直し、差分を確かめる。
- PowerShell のスクリプトは Windows PowerShell 5.1 で動く書き方にし、UTF-8 の BOM 付きで保存する (CI が確かめる)。
  5.1 でモジュールの関数になっているコマンド (`Get-FileHash`・`New-TemporaryFile`・`New-Guid`・`Format-Hex`・
  `Import-PowerShellDataFile` など) は使わず、.NET で書く (PowerShell 7 から mise などを挟んで 5.1 を起動すると、7 の
  `PSModulePath` を受け継いで読み込めない。CI の既定のシェルは pwsh)。シェルスクリプトは macOS の bash 3.2 で動く
  書き方にする。

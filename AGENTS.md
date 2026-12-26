# 開発と保守

構成、UI・取得・保存の制約、配布手順は [開発ガイド](AGENT_GUIDE.md) を参照する。

- 日本向けのアプリなので、日時の仕様や不具合は日本時間 (JST) での利用を基準に判断する。
  海外との時差や夏時間だけに関わる対応は、明示的な依頼がない限り追加しない。既存の日時の読み取り規則は維持する。
- ツールと辞書は `make setup` で用意する。Windows では `mise install` と `mise run dict` も使える。
- Rust の版は `mise.toml` で固定し、`Cargo.toml` の `workspace.package.rust-version` はそのメジャー・マイナーに合わせる。
  [依存とツールの更新](docs/development.md#依存とツールの更新)では、ライブラリの更新が 0 件でも
  ルートで `depup --github-actions --dry-run --diff` を確認してから `depup --github-actions` を実行する。
- 検証は `mise run lint`、`mise run test`、`mise run licenses -- --check`。配信用の取得定義は隣の `game-news-nexus-config` で管理し、`mise run catalog-check` で検査する。
- 動作確認には一時ディレクトリを `GNN_HOME` に指定し、利用者のデータを使わない。
- 画面はお知らせ・今日の予定・ソース・設定。`GNN_DEV_PAGE` は `news`・`agenda`・`sources`・`settings` を使う。
  色は `crates/gnn-app/assets/theme.json` と `ui::theme::Palette` から取り、共通の見た目は `ui/components/` に置く。
- カタログの取得先は `CATALOG_URL` に固定し、設定項目やフォルダ選択は設けない。
- 購読の読み取り・初期化・保存は `ConfigStore` を通す。`subscriptions.lock` は削除・置換しない。
  OS のファイルロックでプロセス間も排他し、取得できないときは保存せず誤りを返す。
- 起動時は `initialize_subscriptions`、変更時は `update_subscriptions` を使う。古いメモリ上の購読をそのまま保存しない。
  カタログ追加の取り込みも、ロックを取って最新の購読を読んでから行う。
  手元の定義と購読を一緒に変えるときは `ConfigStore::update_local_source` を使い、
  両方の保存が済んでから画面に反映する。失敗時はロックを外す前に YAML を元に戻す。
- 購読の競合テストは `cargo test -p gnn-core config::tests`。書き込み途中のフックと子プロセスで、
  ファイルが一時的に見つからない状態・初回起動の競合を再現する。時間で競合を起こそうとしない。
- `subscriptions.lock` は処理ごとに開き、処理が終わると明示的にロックを外して閉じる。
  子プロセスなどに複製されたハンドルが残っていても、そこで排他区間を終える。常駐や通信のあいだは保持しない。
  同じ処理内で再取得せず、ロック取得済みの内部関数を使う。
- 投稿日時は書かれた時差で読み (決められない時差の名前は読まない)、数字だけの日時は桁の数で決める。
  日付だけの投稿日時はソースの地域時刻でその日のいちばん早い時刻にし、取得する期間は保存期間までにする。
  「3時00分〜5時30分 UTC」のような時間帯では、終了時刻の後ろの時差を開始時刻にも適用する。
  投稿日時の読み取りを変えたら `mise exec -- cargo test -p gnn-fetch dates::tests` で確認する。
- 予定の読み取りの規則 (語・構文・統合・突き合わせ) を変えたら、`crates/gnn-schedule/src/lib.rs` の
  `RULES_VERSION` を上げる。hasami の更新時は `Cargo.toml`・`Cargo.lock`・`crates/gnn-schedule/dict/bundled.json`
  のタグをそろえ、`mise run dict` と `mise run licenses` で辞書とライセンスを更新する。
  期間の見出しを変えたら、同じ記事の開催・販売・交換と、メンテナンス完了後の受け取り期間を
  `mise exec -- cargo test -p gnn-schedule --test cases period_` で確認する。
- 一覧の差し替えや記事内の画像の整理では、保存済みの ID や画像の鍵を読めなければ取得結果を保存しない。
  読み取りに失敗した行を飛ばすと、一部だけを照合した状態で記事や画像を削除してしまう。
- 検索の正規化と強調表示を変えたときは、元の書記素の範囲を `mise exec -- cargo test -p gnn-core text::tests` で確認する。
  正規化で 1 文字が複数に展開され、元の表記に戻した一致範囲が重なるときは、両方の範囲を合わせて強調する。
  本文の抽出と強調は `split_markup` で同じ範囲を読み飛ばす。`script` と `style` の終了タグに空白があっても、後続の本文を残す。
  [検索のベンチマーク](docs/benchmarks/search.md) で短い題名と長い本文を別々に測れる。
- コード分析は `astro-sight`、コミットは日本語の Conventional Commits と詳細な本文を使う。
- 購読更新の手動ベンチマークと測定条件は [docs/benchmarks/subscriptions.md](docs/benchmarks/subscriptions.md)。
  予定の読み取りの所要時間は、利用者の DB のコピー (読み取り専用で開いて作る) を
  `cargo run -p gnn-schedule --release --example evaluate -- <DB> --all --quiet` で読ませ、「時間」の行で比べる。
- 取得の定義は第三者が書く前提で検査する (`SourceConfig::validate`)。秘密の値はヘッダのテンプレートに書いた
  `{{secret:名前}}` の部分だけを展開のときに置き換え、展開し終えた文字列を走査しない。

<p align="center">
  <img src="docs/images/app.png" width="128" alt="Game News Nexus">
</p>

<h1 align="center">Game News Nexus</h1>

<p align="center">
  ゲームのお知らせを集め、メンテナンスやイベントの予定を読み取る Windows・macOS 向け常駐型デスクトップアプリ
</p>

<!-- standard:badges:start -->
<h3 align="center">対応プラットフォーム</h3>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-000000?logo=apple&amp;logoColor=white" alt="macOS">
  <img src="https://img.shields.io/badge/Windows-0078D6" alt="Windows">
</p>

<p align="center">
  <a href="https://github.com/owayo/game-news-nexus/actions/workflows/ci.yml"><img src="https://github.com/owayo/game-news-nexus/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/owayo/game-news-nexus/releases/latest"><img src="https://img.shields.io/github/v/release/owayo/game-news-nexus" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/owayo/game-news-nexus" alt="License"></a>
</p>
<!-- standard:badges:end -->

---

読みたいゲームを選ぶと、公式のお知らせが定期的に届きます。「今日の予定」には、複数のゲームのメンテナンスやイベントが時刻順に並びます。予定を選ぶと、日時の根拠になった記事が開きます。

<p align="center"><img src="docs/images/screenshot.png" width="800" alt="Game News Nexus のお知らせ画面。ピックアップ、お知らせ一覧、本文と読み取ったガチャの予定を表示"></p>

## 機能

| 機能 | 内容 |
| --- | --- |
| お知らせの収集と閲覧 | RSS / Atom、JSON API、HTML の記事を収集し、新しい順の一覧と本文を並べます。画像も表示できます。ウィンドウの幅に合わせて、3 列・細いナビ・一覧と本文の切り替えに並べ方を変えます。 |
| 予定の読み取り | 題名と本文からメンテナンス・イベント・生放送などの日時を読み取ります。本文を取り直し、追記された終了・延長・中止・延期も反映します。根拠の記述も確認できます。 |
| 今日・明日の予定 | 複数の記事に分かれた予告や追記を 1 件の予定にまとめます。同じ記事にあるガチャの開催期間とパックの販売期間は分けて表示します。開始日や終了日で絞り込んだり、直近の予定を一覧の上部にまとめたりできます。メンテナンス中のゲームにはサイドバーに印が付きます。 |
| 検索と既読管理 | タイトルや本文を検索し、一致した箇所を元の表記のまま強調します。全角・半角や大文字・小文字を区別せず、「ガチャ」で「ｶﾞﾁｬ」、「!!」で「‼」も見つかります。ゲームごとの未読数も確認できます。 |
| 常駐と通知 | ウィンドウを閉じても収集を続け、ゲームごとにアイコン付きで新着を通知します。アプリ本体の更新は起動時と 24 時間ごとに確認し、新版の通知から配布ページを開けます。自動起動やゲームごとの取得間隔も設定できます。 |
| 一般版と FANZA 版 | DMM GAMES のゲームは一般版のお知らせを取得します。設定で 18 歳以上であることを確かめて同意すると、FANZA GAMES の成人向けの版があるゲームはその版を取得し、FANZA GAMES だけのゲームも選べます。切るといつでも一般版に戻ります。 |
| 手元の取得定義 | カタログにないゲームを追加し、既存の定義を自分用に調整できます。 |
| ゲームのアイコン | ゲームごとに、その日最初にお知らせを取得するときにアイコンの更新を確認します。「ソース」から手動で再取得したり、画像ファイルや画像 URL を指定して好きな範囲を切り抜いたりできます。Windows ではゲームの exe からも選べます。 |

## 動作環境

| OS | CPU |
| --- | --- |
| Windows 10 / 11 | x64 (x86_64) |
| macOS 11.0 以降 | Apple Silicon (arm64) |

初回のカタログの取り込みと、お知らせの取得にはインターネット接続が必要です。

## インストール

<!-- standard:install:start -->
[GitHub Releases](https://github.com/owayo/game-news-nexus/releases/latest) の **Assets** からお使いの環境に合うファイルをダウンロードします。インストーラーを実行するか、アーカイブを展開してアプリを起動します。各リリースには、取得したファイルを確かめるための `SHA256SUMS-<バージョン>.txt` も添付しています。

| プラットフォーム | ファイル |
|---|---|
| macOS (Apple Silicon) | `game-news-nexus-<バージョン>-macos-arm64.dmg` |
| Windows (x86_64) | `game-news-nexus-<バージョン>-windows-x64-setup.exe` |

Apple Silicon の Mac では、DMG を開いてアプリを「アプリケーション」にドラッグします。

Windows では `-setup.exe` を実行します。現在のユーザーだけにインストールでき、管理者権限は不要です。
<!-- standard:install:end -->

### Windows

インストール後はスタートメニューから「Game News Nexus」を開きます。インストール先は `%LOCALAPPDATA%\Programs\Game News Nexus` です。

インストーラーは未署名です。「Windows によって PC が保護されました」と表示された場合は、ダウンロード元とチェックサムを確認してから「詳細情報」→「実行」を選びます。

更新時はインストーラーが起動中のアプリを終了させてからファイルを入れ替えます。Windows の「設定」からアンインストールしても、設定と記事のデータは残ります。

### macOS

「アプリケーション」から「Game News Nexus」を開きます。DMG の中やダウンロードフォルダから直接起動すると、自動起動を登録できません。

アプリは Apple の公証を受けていません。初回起動が止められた場合は、ダウンロード元とチェックサムを確認してから「システム設定」→「プライバシーとセキュリティ」で起動を許可します。

アンインストールする場合は、アプリの設定で自動起動を切ってから終了し、`/Applications/Game News Nexus.app` を削除します。

## 使い方

1. 「ソース」画面で読みたいゲームをオンにします。
2. 「お知らせ」で記事を選ぶと本文が開き、既読になります。タイトルや本文を[検索](docs/usage.md#お知らせの検索)すると、一致した箇所を元の表記で強調します。
3. 「今日の予定」で、今日・明日のメンテナンスやイベント、ガチャの開始・終了時刻を確認します。
4. 「設定」で取得間隔・通知・自動起動を調整します。ウィンドウを閉じたあとの動作も設定できます。

ゲームごとの取得定義をまとめたカタログは、起動時と 1 日 1 回、[game-news-nexus-config](https://github.com/owayo/game-news-nexus-config) から取り込みます。

最初の取り込みでは、HoYoverse のゲームだけがオンになります。DMM GAMES のタイトルや FGO、ウマ娘、ゲームメディアは「ソース」で選べます。DMM GAMES は一般版が既定で、設定の「成人向けのソースを使う」で FANZA 版に切り替えられます。カタログが更新されても、ゲームごとの選択は変わりません。

あとからカタログに加わったゲームは、「ソース」の「未使用」からオンにします。設定で「新しいゲームを自動で追加する」を選ぶと、HoYoverse に新しく加わったゲームが自動でオンになります。

追加してほしいゲームがあれば、公式のお知らせの取得定義 (YAML) を [game-news-nexus-config](https://github.com/owayo/game-news-nexus-config) にプルリクエストで送ってください。

ウィンドウを閉じている間も、常駐中は「すべてのお知らせ」の未読件数を確認できます。Windows ではタスクトレイのアイコンに件数を表示します。100 件以上は「99+」になり、ポインターを合わせると正確な件数が分かります。macOS ではメニューバーのアイコンの横に件数を表示します。どちらも未読がなくなると数字が消えます。

アイコンのメニューから「開く」「今すぐ取得」「終了」を選べます。`Ctrl` + `Q`（macOS は `⌘` + `Q`）で終了するときは、取得中の通信を取り消し、データベースへの書き込みが済むのを待ちます。終了の途中にもう一度起動したときは、終わるのを待ってから起動し直します。

キーボード操作や予定の読み取り、画像の扱いと制約は[使い方の詳細](docs/usage.md)にまとめています。画面を出さずに 1 回だけ取得する方法や常駐中のアプリを終了するコマンドは、[コマンドライン](docs/cli-reference.md)を参照してください。

## 設定

ゲームの選択や取得間隔はアプリの画面で設定できます。カタログにないゲームは、取得方式を選んで手元の定義を作り、「テスト取得」で確認します。カタログを自分用にコピーして調整することもできます。

配信用カタログでは各ゲームの `icon` が必須です。公式サイトの favicon など、公開されているアイコン画像の URL を指定します。この画像がゲーム一覧の初期アイコンになります。

| 内容 | Windows | macOS |
| --- | --- | --- |
| 設定・購読 | `%APPDATA%\game-news-nexus\config\` | `~/Library/Application Support/game-news-nexus/` |
| 記事・ログ | `%APPDATA%\game-news-nexus\data\` | `~/Library/Application Support/game-news-nexus/` |
| 画像キャッシュ | `%LOCALAPPDATA%\game-news-nexus\cache\images\` | `~/Library/Caches/game-news-nexus/images/` |

`GNN_HOME` を指定すると、データをそのディレクトリの下にまとめられます。定義の書き方・秘密の値・取得先の制限は [設定の詳細](docs/configuration.md)を参照してください。

ソースからのビルドや検証の手順は[開発ガイド](docs/development.md)にまとめています。

## ライセンス

<!-- standard:license:start -->
[MIT](LICENSE)
<!-- standard:license:end -->

配布物には、組み込んだ Rust のクレートと辞書のライセンスも含みます。[第三者のライセンス](crates/gnn-app/assets/licenses/README.md)を参照してください。

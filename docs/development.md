# 開発

## ソースから動かす

Game News Nexus は Rust と [gpui](https://gpui.rs)（[gpui-kit](https://gpui-kit.com)）で作っています。ビルドには [mise](https://mise.jdx.dev/) と、Windows では MSVC の x64 ビルド環境、macOS では Xcode Command Line Tools が必要です。

```bash
git clone https://github.com/owayo/game-news-nexus.git
cd game-news-nexus
mise install
```

動作確認用の設定と記事を普段のデータから分けるには、起動前に環境変数 `GNN_HOME` に一時ディレクトリを指定します。

```bash
mise run run
```

ビルドするタスク (`build`・`run`・`test`・`lint`・`release`・`fetch-once`) は最初に `mise run dict` を実行します。予定の読み取りに使う辞書 (IPAdic、約 15 MB) を hasami のリリースから `crates/gnn-schedule/dict/` に取得し、`bundled.json` に記録した大きさと SHA-256 で照合します。辞書が一致すれば再取得しません。`cargo` を直接使うときは、先に `mise run dict` を実行してください。

リリース版をビルドするには次のコマンドを使います。

```bash
mise run release
```

`target/release/game-news-nexus.exe` (macOS は `target/release/game-news-nexus`) ができます。辞書も埋め込むので、1 つの実行ファイルで動きます。インストーラーと DMG の作り方は[配布物を作る](#配布物を作る)を参照してください。

### 手元にインストールする

Windows ではエクスプローラーから `install.bat` を実行できます。[Inno Setup の準備と更新時の動作](#配布物を作る)を確認してください。

macOS では次のコマンドでビルドし、アプリを `/Applications` に入れます。場所を変えるには `INSTALL_DIR` を指定します (例 `make install INSTALL_DIR="$HOME/Applications"`)。

```bash
make install
```

## 開発用コマンド

<!-- standard:dev:start -->
[mise](https://mise.jdx.dev/) が必要です。ツールの版は `mise.toml` で固定しています。

```bash
make setup   # ツールチェーン (mise) と依存を取得する
make ci      # CI と同じ検査 (書き換えない)
```

| コマンド | 説明 |
|---|---|
| `make setup` | ツールチェーン (mise) と依存を取得する |
| `make build` | デバッグ版をビルドする |
| `make release` | リリース版をビルドする |
| `make bundle` | リリース版をアプリにまとめる |
| `make dev` | デバッグ版のアプリを起動する |
| `make test` | テストを実行する |
| `make lint` | clippy を警告ゼロで通す |
| `make fmt` | コードを整形する (書き換える) |
| `make fmt-check` | 整形済みかを確かめる (書き換えない) |
| `make check` | 整形と静的検査 (書き換えない) |
| `make ci` | CI と同じ検査 (書き換えない) |
| `make install` | リリース版のアプリを INSTALL_DIR に入れる |
| `make uninstall` | INSTALL_DIR からアプリを取り除く |
| `make clean` | ビルド成果物を消す |

`make` でターゲットの一覧を表示します。リリースは GitHub Actions で行います (**Actions → Release → Run workflow**)。
<!-- standard:dev:end -->

### プロジェクト固有のタスク

| コマンド | 内容 |
| --- | --- |
| `mise run run` | アプリを起動 |
| `mise run catalog-check` | 隣にクローンした game-news-nexus-config を検査 |
| `mise run icons` | アプリアイコンを書き出す |
| `mise run licenses -- --check` | 第三者のライセンスの一覧を確認 |
| `mise run installer` | Windows のインストーラーを作成 |
| `mise run dmg` | macOS の DMG を作成 |

性能の測定方法と結果は、[購読の更新](benchmarks/subscriptions.md)と[検索と強調表示](benchmarks/search.md)にまとめています。

## 構成と検証

```text
crates/
├── gnn-core/      ドメインモデル・取得の定義のスキーマ・カタログ・購読・SQLite ストア・予定の型と表
│                  (通信と UI に依存しない)
├── gnn-fetch/     取得エンジン: HTTP (取得先の制限)・定義の解釈・本文の整形・日時・画像キャッシュ・カタログの取り込み
├── gnn-schedule/  予定の読み取り (hasami の形態素解析。辞書 IPAdic を埋め込む)
│   └── dict/      固定した辞書のリリース・大きさ・SHA-256 (bundled.json)。辞書は mise run dict で取る
├── gnn-cli/       gnn コマンド: カタログの検査・実サイトでの試行・JSON Schema の書き出し
└── gnn-app/       gpui のアプリ: 画面・常駐の定期取得・トレイ (macOS はメニューバーと Dock)・通知・二重起動の防止と --quit
    └── assets/
        ├── icons/     アプリアイコン (元の絵は SVG。`mise run icons` で .ico・.icns・PNG を書き出す)
        └── licenses/  配布物に入れる第三者のライセンス (Rust のクレートの一覧 THIRD_PARTY_LICENSES.md・IPAdic の辞書など)
tools/
├── dict/          辞書の取得と照合 (gnn-dict。mise run dict)
├── icons/         アイコンの書き出し (gnn-icons)
└── licenses/      クレートのライセンスの一覧を cargo-about で作って確かめる (gnn-licenses。mise run licenses)
packaging/         配布物のひな形 (Windows は Inno Setup のスクリプト、macOS は Info.plist)
└── licenses/      クレートのライセンスの一覧の設定 (about.toml・allowlist.toml) とひな形 (about.hbs)
scripts/           配布物を作る・確かめるスクリプト
.github/workflows/ CI (ci.yml) とリリース (release.yml)
```

```bash
mise run test
```

```bash
mise run lint
```

カタログを検査するには、game-news-nexus-config をこのリポジトリの隣にクローンします。

```bash
git clone https://github.com/owayo/game-news-nexus-config ../game-news-nexus-config
```

```bash
mise run catalog-check
```

```bash
mise run catalog-try
```

`gnn` コマンドは、カタログのリポジトリの CI でも使います。

```bash
cargo install --locked --git https://github.com/owayo/game-news-nexus gnn-cli
```

| コマンド | 説明 |
| --- | --- |
| `gnn check <カタログ>` | 書式・決まり・CSS セレクタ・JSON Schema の古さを検査する |
| `gnn try <カタログ> [ID ...] [--adult-consent]` | 実サイトから取得し、段ごとの件数と記事の先頭を出す。成人向けのソース (`adult: true`) は `--adult-consent` (18 歳以上で、成人向けの内容を取得することに同意する場合だけ付ける) のときだけ試し、GitHub Actions の中では記事の題名と本文を出さない |
| `gnn schema [--out <ファイル>]` | 取得の定義の JSON Schema を書き出す |
| `gnn convert <sources.toml> <出力先>` | 書式 1 (TOML) の定義を YAML に変換する |

`gnn try` のプレビューでは、投稿日が日付だけならソースの地域の日付を表示します。時刻があるときは日本時間に直し、末尾に `JST` を付けます。

`gnn-cli` は辞書 (gnn-schedule) にも形態素解析器の hasami にも依存しないので、`mise run dict` をしなくてもビルドできます。

### 配布物を作る

Windows のインストーラー (Inno Setup) と macOS の DMG は、リリースビルドの実行ファイルから作ります。出力は `target/dist/` です。Windows の実行ファイルは C ランタイムを静的にリンクします (`.cargo/config.toml`。 既定の MSVC のビルドは VCRUNTIME140.dll を使い、入っていない PC で起動できません)。

Windows では Inno Setup 6.3 以降が必要です。Winget では `winget install --id JRSoftware.InnoSetup -e` で入れられます。

Windows の `install.bat` は、Inno Setup が見つからなければ公式のポータブル版を取得し、SHA-256 を確認して Cargo の出力先の `tools/` に置きます。Inno Setup を任意の場所に置いた場合は、環境変数 `ISCC` に `ISCC.exe` のパスを指定できます。

ビルドとインストーラーの作成が済むと、`install.bat` は更新先で起動中のアプリを `taskkill /F` で終了させます。現在のユーザー向けに確認画面なしで上書きし、更新前に動いていたアプリはトレイに戻ります。最後にインストール先の実行ファイルをビルドしたものと照合します。

インストーラーだけを作る場合は、次のコマンドを使います。

```powershell
mise run dict
mise run release
mise run installer
```

macOS (Apple Silicon) では次のコマンドで DMG を作ります。配布用のアプリは ad-hoc で署名し、公証はしません。`.app` だけを作る場合は、最後に `mise run bundle` を使います。

```bash
mise run dict
mise run release
mise run dmg
```

`cargo build --release --target <ターゲット>` で作ったときは `mise run installer -- -Target <ターゲット>`・ `mise run dmg -- --target <ターゲット>` のように渡します。

| ファイル | 中身 |
| --- | --- |
| `packaging/windows/game-news-nexus.iss` | Inno Setup のスクリプト。利用者ごとに入れ、アプリと同じ名前・AppUserModelID のショートカットを作る |
| `packaging/macos/Info.plist` | .app の Info.plist のひな形 (bundle id は `io.github.owayo.game-news-nexus`。実行ファイルには埋め込まない) |
| `scripts/build-installer.ps1` | インストーラーを作る。ショートカットの ID などがアプリのコードと同じかも照らす |
| `scripts/bundle-macos.sh` | .app を作って署名し、DMG にする |
| `scripts/test-installer-windows.ps1` | インストーラーを入れて・更新して・消して確かめる。起動中のアプリを `--quit` で終わらせることと、終わらないときに今までの方法で閉じることも確かめる (CI 専用。スタートメニューとレジストリを書き換える) |
| `scripts/test-installer-fixture.cs` | インストーラーの検査でアプリの代わりに入れる小さな実行ファイル (C#。.NET Framework の csc.exe で作る)。`--quit` に応じる動きと応じない動きを持つ |
| `scripts/test-bundle-macos.sh` | .app と DMG の作り方を、アプリの代わりの小さな実行ファイルで確かめる (`mise run test-bundle`) |

### 第三者のライセンスの一覧

配布物には `LICENSE` と `crates/gnn-app/assets/licenses/` をそのまま入れます。Windows ではインストール先の `licenses`、macOS では `Game News Nexus.app/Contents/Resources/licenses` にあります。

実行ファイルに組み込む Rust のクレートは間接の依存を含めて約 550 個あります。[cargo-about](https://github.com/EmbarkStudios/cargo-about) でライセンス一覧 `THIRD_PARTY_LICENSES.md` を作り、リポジトリに含めています。依存か `packaging/licenses/` を変えたら作り直してください。古いままだと CI が止まります。

```bash
mise run licenses
```

`mise run licenses -- --check` は作り直さずに、古くないかだけを確かめます (CI が実行します)。作るときに次のどれかに 当たると、全部を出して止まります。

- `packaging/licenses/about.toml` の `accepted` にないライセンスのクレートが入った
- cargo-about が警告を出した (`clarify` に書いた本文のファイルの SHA-256 が、クレートを上げて変わった など)
- クレートの本文が見つからず SPDX の標準の文面に置き換わったのに、理由が `packaging/licenses/allowlist.toml` にない
- 一覧に載せるライセンスが、クレートの Cargo.toml のライセンスの式を満たさない (`clarify` が古い)
- クレートの中の NOTICE や、下の階層のライセンスのファイル (内包したコードのものなど) が一覧に入らず、理由もない

| ファイル | 中身 |
| --- | --- |
| `packaging/licenses/about.toml` | cargo-about の設定。使ってよいライセンスとその優先順・対象 (gnn-app と配る 2 つのターゲット)・本文を拾えないクレートの本文のファイル (`clarify`) |
| `packaging/licenses/allowlist.toml` | 原文を取得できず標準の文面を載せるクレートと、一覧に入れないライセンスのファイル (どちらも理由付き) |
| `packaging/licenses/about.hbs` | 一覧のひな形 (Handlebars) |
| `tools/licenses/` | cargo-about を呼んで結果を確かめ、ひな形に当てはめる (gnn-licenses) |

### CI とリリース

- CI (`.github/workflows/ci.yml`) は Windows と macOS で、書式と Clippy、テスト（macOS は `make setup` と `make ci`、Windows は `mise run dict`、`mise run lint` と `cargo test --locked --workspace`）、配布物に入れるクレートのライセンス一覧 (`mise run licenses -- --check`) を検査します。辞書がなくても `gnn-cli` をビルドできることも確かめます。配信用カタログの検査は、隣に `game-news-nexus-config` を置いて `mise run catalog-check` で実行します。
- 配布物の CI では代わりの実行ファイルでインストーラーと DMG を作ります。Windows ではインストール・起動中の更新・アンインストールも試します。起動中のアプリは `--quit` で終了させ、応答しない場合の終了処理も確認します。ワークフローとシェルスクリプトは `mise run lint-scripts` (actionlint・shellcheck) で検査します。
- リリースは、Actions の「Release」を `main` で実行します (`dry_run` にすると版の計算だけ)。CI が通ったコミットからだけ出し、 版を日本時間の `yy.m.連番` (連番は月ごとに 100 から) で決めて `Cargo.toml` と `Cargo.lock` に書き、タグを付けます。 Windows のインストーラー・macOS の DMG・`SHA256SUMS-<version>.txt` を Release に添付し、公開した添付を照らします。

### 依存とツールの更新

[depup](https://github.com/owayo/depup) で依存とツールを更新します。ライブラリの更新が 0 件でも、リポジトリのルートで GitHub Actions の差分を確認し、別のコマンドで適用します。

```bash
depup --install
depup --github-actions --dry-run --diff
depup --github-actions
```

hasami を更新したときは、`Cargo.toml` と `Cargo.lock` のタグに合わせて[辞書の固定情報](../crates/gnn-schedule/dict/README.md)を更新し、`mise run dict` を実行します。依存を更新したら `mise run licenses` でライセンス一覧を作り直します。

mise のタスクに固定したツールは depup の更新対象外です。`lint-scripts` の actionlint・shellcheck と `licenses` の cargo-about は、公開から 14 日以上たった版に手で上げます。

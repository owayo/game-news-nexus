# 設定

## データの場所

| 内容 | 場所 |
| --- | --- |
| アプリ設定 | `%APPDATA%\game-news-nexus\config\settings.toml` |
| ゲームの on/off と手元だけの上書き (アイコン・取得間隔など) | `%APPDATA%\game-news-nexus\config\subscriptions.toml` |
| 手元の取得の定義 | `%APPDATA%\game-news-nexus\config\sources\<id>.yaml` |
| 秘密の値 | `%APPDATA%\game-news-nexus\config\secrets.toml` |
| 記事 (SQLite) | `%APPDATA%\game-news-nexus\data\nexus.db` |
| 取り込んだカタログの控え | `%APPDATA%\game-news-nexus\data\catalog.json` |
| 切り抜いたアイコン | `%APPDATA%\game-news-nexus\data\icons\` |
| ログ | `%APPDATA%\game-news-nexus\data\logs\` |
| 起動中のアプリのロックと連絡先 (二重起動の防止と `--quit`。`instance.port` には起動ごとの合言葉が入る) | `%APPDATA%\game-news-nexus\data\instance.lock`・`instance.port` |
| 画像キャッシュ | `%LOCALAPPDATA%\game-news-nexus\cache\images\` (最大 1 GB、最後に確かめてから 180 日。配信元の ETag・Last-Modified と、書いたときの長さ・SHA-256 は画像の横の `.meta`) |
| 新着通知に添えるアイコン | `%LOCALAPPDATA%\game-news-nexus\cache\notification-icons\` (新着を通知するときに、作成から 7 日以上たった画像を削除します) |

macOS では、Windows の `config` と `data` に置くものを `~/Library/Application Support/game-news-nexus/` にまとめて置きます (例: `settings.toml`・`sources/<id>.yaml`・`nexus.db`・`logs/`)。`~/Library/Caches/game-news-nexus/` の下に、画像キャッシュは `images/`、通知用のアイコンは `notification-icons/` を使います。

環境変数 `GNN_HOME` を指定すると、すべてをそのディレクトリの下 (`config`・`data`・`cache`) に置きます。手で編集した場合は、アプリを起動し直すと読み込みます。

## ニュースの自動取得

「設定」→「自動取得」→「取得の間隔」で、1 時間以上の間隔を指定できます。「カスタム」では 90 分など、分単位で指定できます。ゲームごとに間隔を指定する場合も最短は 60 分です。設定に 60 分未満の値が残っている場合は、60 分ごとに取得します。

## 旧形式の記事と画像を移す

「設定」で「game_info.jsonl の書き出し先」を指定すると、取得のたびに記事を書き出します。旧形式から取り込んだ手元の画像は、同じフォルダに `game_info-image-` で始まるファイル名で保存します。元のファイル名や保存場所は書き出しません。

別の PC へ移すときは、`game_info.jsonl` と画像ファイルを同じフォルダにコピーし、「設定」の「game_info.jsonl を取り込む」でその JSONL ファイルを選びます。画像を復元できない箇所には「[画像を復元できません]」と表示します。

過去に書き出した画像は、記事が非表示になった後も自動では消えません。ほかの人に渡す場合は空のフォルダを指定して書き出し、内容を確認してください。

## 使っていない記事の整理

「設定」→「記事の保存」→「使っていないソースの記事を整理」で、ソース画面で OFF にしたか、取得定義がなくなったソースの記事数を確認できます。「削除」を押すと対象の記事と既読状態、読み取った予定を削除します。整理の確認後に ON にしたソースや取得中のソースの記事は対象から外れます。

## カタログ

ゲームごとの取得の定義は [game-news-nexus-config](https://github.com/owayo/game-news-nexus-config) に 1 ゲーム 1 ファイルの YAML で置いています。有志の PR で増やしていく前提です。

アプリは起動時と 1 日 1 回、別リポジトリの `main` からカタログを取り込みます。初回の取り込みにはインターネット接続が必要です。通信できないときは取得済みの控えを使い、控えがなければ約 5 分後に再試行します。

カタログを初めて取り込んだときは、HoYoverse のゲーム (原神・崩壊：スターレイル・ゼンレスゾーンゼロなど) だけが on になります。DMM GAMES、「ゲーム公式」、ゲームメディア (4Gamer.net・GAME Watch・AUTOMATON) は初期状態で off です。ソース画面で読みたいものを on にできます。

あとからカタログに加わったゲームは、自動では追加しません。off のまま一覧に加わるので、ソース画面の「未使用」から読みたいものを on にします。off にしたゲームは、カタログが更新されても off のままです。

「設定」→「カタログ」→「新しいゲームを自動で追加する」を入れると、初期状態で on のグループ (現在は HoYoverse) に新しく加わったゲームを自動で on にします (`settings.toml` の `auto_add_new_games`。既定は `false`)。切っているあいだに加わったゲームは、あとで入れても on になりません。成人向けだけのゲームは、この設定を入れても off のまま加わります。

カタログを初めて取り込んだかどうかは、`subscriptions.toml` の `catalog_initialized` に残します。この項目がなくても、ゲームが 1 つ以上入っていれば取り込み済みとして扱います。互換性を保つため、この場合は項目を書き足しません。

取り込みはファイルごとに判断します。読めないファイルや、このアプリより新しい版を求めるファイル (`min_app_version`) は、そのゲームの前の版を使い続けます。前の版がなければ、ソース画面に「アプリ X 以降」と出します。

取得先は上記のリポジトリに固定しています。設定画面では取り込み状況を確認でき、「今すぐ取り込む」で更新できます。

### 一般版と FANZA 版 (成人向けのソース)

初期設定では一般版 (DMM GAMES) のお知らせを取得します。成人向けのソース (FANZA GAMES) は取得せず、まだ取り込めないものも含めて「ソース」に名前を表示しません。

「設定」で「成人向けのソースを使う (FANZA GAMES など)」をオンにするたびに、年齢の確認が出ます。「私は 18 歳以上です」に印を付けて「同意して有効にする」を押すと、同意した時刻を `settings.toml` の `adult_consented_at` に記録します。

| ゲームの配信先 | 有効にしたときの動作 |
| --- | --- |
| DMM GAMES と FANZA GAMES の両方 | FANZA 版のお知らせに切り替わります。一般版のオン・オフ、アイコン、取得間隔を引き継ぎます。 |
| FANZA GAMES のみ | 「ソース」にオフの状態で加わります。読みたいゲームをオンにしてください。 |

設定をオフにすると、取得中の通信を取り消し、成人向けのお知らせを一覧・今日の予定・通知から隠します。記事を直接開くことも、旧形式で書き出すこともできません。保存済みの記事は残り、もう一度有効にすると読めます。

#### 版ごとの取得定義

カタログでは版ごとにソースを分けます。FANZA 版には `adult: true` を書き、一般版もある場合は `general_edition` に一般版のソース ID を指定します。

手元の定義でも `adult: true` と書くと成人向けとして扱います。カタログの成人向けソースを手元で上書きしても一般向けにはできません。版の組み合わせはカタログで決まるため、手元だけのソースには `general_edition` を指定できません。

一般版のソースに FANZA 版の取得先から集めた記事があり、FANZA 版の定義に `inherit_articles: true` がある場合は、その組を初めて読み込んだときに 1 度だけ記事を FANZA 版へ移します。既読状態と予定も引き継ぎます。

## 取得の定義

取得の定義は YAML で、1 ファイルに 1 つのゲームを書きます。処理の流れは段で決まっていて、各段で何をするかを書きます。

1. `prepare` (任意): 事前に取得し、応答から値を取り出して `{{vars.名前}}` にする
2. `lists`: 一覧を取得して記事の候補を作る。複数書くと宣言順にまとめる。上限付きのページ送りもできる
3. まとめ (アプリが行う): 重複・取得済み・古い記事を除く
4. `detail` (任意): 残った記事だけ詳細ページを取る
5. `body`: 本文を整える (置換・要素の除去・改行など)

```yaml
# ミストトレインガールズ
schema: 2
min_app_version: '26.11.6'
id: mist_train_girls
name: ミストトレインガールズ
icon: 'https://media.games.dmm.com/freegame/app/659943/200.gif'
lists:
  - kind: json
    request:
      url: 'https://fd-misttrain-prod.azurefd.net/api/info/news?gameVersion=2'
    items: '/articles'
    filter:
      - { pointer: '/visible', eq: true }
    fields:
      id: '/articleUrl'
      title: '/title'
      published: '/date'
      image: '/bannerImgUrl'
detail:
  kind: html
  request:
    url: 'https://fd-misttrain-prod.azurefd.net/api/info/news?id={{item.id}}'
body:
  image_in_body: true
```

書き方の詳細 (取得方式・取り出す項目・条件・ページ送り・差し込み・本文の整形) は、カタログの [CONTRIBUTING.md](https://github.com/owayo/game-news-nexus-config/blob/main/CONTRIBUTING.md) にまとめています。手元の定義もカタログと同じ書き方です。

- 配信用カタログでは、各 YAML の `icon` にログインせずに取得できる画像の HTTP または HTTPS URL を指定します。公式サイトの favicon やゲームのアイコン画像が使えます。手元だけの定義では省略できます。
- YAML は 1.2 の決まりで厳格に読みます。文字列は単一引用符で囲んでください (`#` で始まるセレクタや `{{` で始まるテンプレートを YAML の記号と取り違えないため)。アンカー・エイリアス・マージ・独自タグは使えません。
- アプリのソース画面では、フォームか YAML タブで書けます。YAML タブで書いたコメントは、フォームで値を変えない限りそのまま保存します。
- 記事は `id` → `url` → `title` の順で見分けます。訂正で新着扱いにならないよう、できるだけ `id` を指定してください。
- 投稿日時に「11月6日 3時00分 UTC」のように時差が書かれていれば、その時差を使います。時差の指定がなければソースの `timezone`（既定は `Asia/Tokyo`）で読みます。`IST` や `BST` など地域によって時差が異なる略称では、投稿時刻を推測しません。
- 本文の予定 (メンテナンスの日時など) を読む地域時刻は、投稿日時の `timezone` とは別に `schedule:` で書けます。HoYoverse の 3 タイトルは、本文の日時を日本時間で、「サーバー時間」と書かれた日時を UTC+8 で読みます。`schedule:` を変えても取得し直さず、保存済みの記事から読み直します。

### 取得のたびに URL が変わる画像

同じ画像でも署名・期限・取得時刻によって URL が変わる場合は、`url_identity` の `ignore_query` に比較から外すクエリパラメーターを指定します。ガールズクリエイション・ドットアビス・Twinkle☆Star Knights で使っています。

```yaml
url_identity:
  images:
    - origin: 'https://cdn.gc.dmmgames.com'
      path_prefix: '/secure/img/'
      ignore_query: ['s', 't']
```

記事の変更を調べるときとキャッシュを探すときだけ、指定したパラメーターを無視します。署名だけが変わっても記事を更新扱いにせず、画像も取り直しません。指定していない `?v=2` のような版の変更は、中身が変わった印として扱います。

画像の取得には署名を含む元の URL を使います。キャッシュになく署名も期限切れなら、ソースを取り直して新しい URL で取得します。詳細ページの画像なら記事の詳細も取り直します。再取得の条件は[使い方の制限](usage.md#制限)を参照してください。

### 秘密の値 (`secrets.toml`)

手元の定義では、ヘッダの値に `{{secret:名前}}` と書くと `secrets.toml` の値に置き換えます。カタログの定義では使えません (第三者が書いた定義に、利用者の秘密の値を送らせないため)。置き換えるのは定義に書いた `{{secret:名前}}` だけで、取得先の応答から差し込んだ値 (`{{vars.名前}}`・`{{item.url}}` など) に同じ書き方があっても置き換えません。URL・問い合わせ・本文には書けません。

秘密の値を入れたヘッダは、定義に書いた取得先のホストにだけ送ります。詳細の URL (`{{item.url}}`) や「次へ」のリンクが別のホストを指しているときは、そのホストへは送らずに取得の失敗として報告します (配信元が決めた URL に秘密の値を送らないため)。ホストの変わるリダイレクトでも送りません。

```toml
[values]
mist_cookie = "session=..."
```

### 取得先の制限

- カタログの定義は、インターネット上のアドレスだけに取得します。localhost・LAN・リンクローカルへは、名前解決したアドレスとリダイレクト先も確かめて接続しません。
- 手元の定義も、既定では同じ制限です。自分のサーバーなどを読むときは、編集画面の 「手元のネットワーク (localhost・LAN) への取得を許す」を on にします。
- 本文の画像は、どの定義のものでも手元のネットワークへは取りに行きません。

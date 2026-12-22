//! 語の一覧と、名詞句 (正規化した表層をつないだもの) の意味。
//!
//! IPAdic は複合語を細かく分ける (`日時` → `日` + `時`、`SPクラウド版` → `SP` + `クラ` + `ウド` + `版`) ので、
//! 名詞句の意味は形態素ごとではなく、名詞の並びをつないだ文字列の語の並びで決める。

use gnn_core::schedule::PeriodKind;

/// 述語の意味。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Action {
    /// 実施・行う。
    Execute,
    /// 開始。
    Start,
    /// 終了・完了。
    End,
    /// 延長・継続。
    Extend,
    /// 延期。
    Postpone,
    /// 中止・取りやめ・見送り。
    Cancel,
    /// (サービスの) 再開。メンテナンスの終わりを表す。
    Resume,
    /// 予定・予想・見込み。
    Plan,
    /// 変更。
    Change,
    /// 開催・開放・公開 (イベントなど)。
    Hold,
    /// 販売。
    Sell,
    /// 配布・受け取り・交換。
    Distribute,
    /// ある・ござる。
    Exist,
}

/// 述語の原形 (または サ変名詞) の意味。
pub(crate) fn action_of(lemma: &str) -> Option<Action> {
    Some(match lemma {
        // IPAdic は「行った」を 行く と読むことがある (「メンテナンスを行った」の 行う)。
        "実施" | "行う" | "行く" | "実行" | "執り行う" | "実施中" => Action::Execute,
        "開始" | "始める" | "始まる" | "スタート" => Action::Start,
        "終了" | "完了" | "終える" | "終わる" | "明ける" | "解除" | "完了済み" | "終了済み" => {
            Action::End
        }
        "延長" | "継続" | "再延長" => Action::Extend,
        "延期" | "順延" | "繰り下げ" | "繰り下げる" | "先送り" => Action::Postpone,
        "中止" | "取りやめる" | "取り止める" | "取りやめ" | "取り止め" | "見送る" | "見送り"
        | "見合わせる" | "見合わせ" | "キャンセル" => Action::Cancel,
        "再開" => Action::Resume,
        "予定" | "予想" | "見込む" | "見込み" | "想定" | "予想される" => {
            Action::Plan
        }
        "変更" | "更新" => Action::Change,
        "開催" | "開放" | "公開" | "実装" | "登場" | "追加" | "配信" | "放送" | "解放"
        | "開始予定" => Action::Hold,
        "販売" | "発売" | "再販" | "販売開始" => Action::Sell,
        "配布"
        | "付与"
        | "受け取る"
        | "受け取り"
        | "お受け取り"
        | "受取"
        | "交換"
        | "送る"
        | "お送り"
        | "お届け"
        | "プレゼント"
        | "補填"
        | "補てん"
        | "補償"
        | "お受け取りいただける"
        | "受け取れる" => Action::Distribute,
        "ある" | "ござる" | "あり" => Action::Exist,
        _ => return None,
    })
}

/// 軽い動詞 (サ変名詞を述語にする・目的語の動作をそのまま表す)。
pub(crate) fn is_light_verb(lemma: &str) -> bool {
    matches!(
        lemma,
        "する" | "いたす" | "致す" | "させる" | "できる" | "なさる" | "行う" | "おこなう"
    )
}

/// メンテナンスの語を含むか (`メンテナンス` `メンテ`)。
pub(crate) fn has_maintenance(text: &str) -> bool {
    text.contains("メンテ")
}

/// メンテナンスに準じる語 (停止を伴うかは文脈で決める)。
pub(crate) fn has_update(text: &str) -> bool {
    text.contains("アップデート") || text.contains("バージョンアップ")
}

/// 名詞句が指す「時」の役割 (`終了時間` `開始日時` `実施期間` など)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimeRole {
    /// 時間帯 (日時・日程・期間・スケジュール)。
    Window,
    Start,
    End,
    /// 期限 (受け取りなど。終わりとして読む)。
    Deadline,
    /// 所要時間。
    Duration,
    /// 対象の条件 (`補償対象` の日時は期間ではない)。
    Eligibility,
    /// 予備日。
    Reserve,
}

/// 名詞句の「時」の役割。
pub(crate) fn time_role(text: &str) -> Option<TimeRole> {
    // 項目名は見た目をそろえるために中に空白を入れることがある (`日 時：` `内 容：` `対 象：`)。
    // 形態素から来る名詞句には空白がないので、取り除いても変わらない。
    let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    let text = compact.trim_end_matches(['(', ')', ' ', ':']);
    if text.ends_with("対象") || text.ends_with("条件") || text.ends_with("ログイン日数")
    {
        return Some(TimeRole::Eligibility);
    }
    if text.contains("予備日") {
        return Some(TimeRole::Reserve);
    }
    if text.contains("所要時間") || text.ends_with("所要") {
        return Some(TimeRole::Duration);
    }
    const START: &[&str] = &[
        "開始日時",
        "開始時間",
        "開始時刻",
        "開始日",
        "開始予定",
        "開始",
        "開催日",
        "受付開始",
        "販売開始",
    ];
    const END: &[&str] = &[
        "終了日時",
        "終了時間",
        "終了時刻",
        "終了日",
        "終了予定時刻",
        "終了予定時間",
        "終了予定日時",
        "終了予定",
        "終了",
        "完了予定",
        "完了",
        "締め切り",
        "締切",
    ];
    const DEADLINE: &[&str] = &["期限", "有効期間"];
    const WINDOW: &[&str] = &[
        "日時",
        "日程",
        "時間",
        "時刻",
        "期間",
        "スケジュール",
        "予定日",
        "予定",
        "実施日",
        "日付",
        "時間帯",
        "開催期間",
    ];
    if END.iter().any(|word| text.ends_with(word)) {
        return Some(TimeRole::End);
    }
    if START.iter().any(|word| text.ends_with(word)) {
        return Some(TimeRole::Start);
    }
    if DEADLINE.iter().any(|word| text.ends_with(word)) {
        return Some(TimeRole::Deadline);
    }
    if WINDOW.iter().any(|word| text.ends_with(word)) {
        return Some(TimeRole::Window);
    }
    None
}

/// 後ろの行を指す語 (`以下の日時` の `以下の`)。
const POINTERS: &[&str] = &["以下の", "下記の", "次の", "以下", "下記"];

/// 後ろの行に書いた時を指すときの時の名詞 (`以下の日時` の `日時`)。`予定` だけの名詞 (`以下の予定`) は
/// 時ではなく予定の中身を指すことがあるので入れない。
const CATAPHORIC_NOUNS: &[&str] = &[
    "日時",
    "日程",
    "期間",
    "時間帯",
    "時間",
    "時刻",
    "スケジュール",
    "日付",
    "予定日",
    "実施日",
];

/// 後ろの行に書いた時を指す語 (`以下の日時` `下記の日程` `下記日程` `次の日時` `以下のとおり`) の「時」の役割。
/// 前置きの文 (`下記の日程にて、メンテナンスを実施いたします。`) の次の日時だけの行は、その文の対象の時。
/// 指すのが時ではない語 (`以下の内容` `以下の期限` `次のメンテナンス`) は読まない。`以下のとおり` は何を
/// 指すかを語では決められないので時間帯とし、続く行が日時だけの値のときにだけ使う (`facts`)。
pub(crate) fn cataphoric_role(phrase: &str) -> Option<TimeRole> {
    let rest = POINTERS
        .iter()
        .find_map(|pointer| phrase.strip_prefix(pointer))?;
    if matches!(rest, "とおり" | "通り") {
        return Some(TimeRole::Window);
    }
    if !CATAPHORIC_NOUNS.iter().any(|noun| rest.ends_with(noun)) {
        return None;
    }
    time_role(rest)
        .filter(|role| matches!(role, TimeRole::Window | TimeRole::Start | TimeRole::End))
}

/// 文が後ろの行に書いた時を指す語を含むか (形態素解析の前に、読む文を選ぶため。`以下の開催期間` のように
/// 間に語を挟むこともあるので、指す語の後ろの数文字に時の名詞があるかで見る)。
pub(crate) fn mentions_cataphora(text: &str) -> bool {
    POINTERS.iter().any(|pointer| {
        text.match_indices(pointer).any(|(at, _)| {
            let head: String = text[at + pointer.len()..].chars().take(8).collect();
            ["とおり", "通り"]
                .iter()
                .chain(CATAPHORIC_NOUNS)
                .any(|noun| head.contains(noun))
        })
    })
}

/// 前置きの文の値の行 (`11月12日(木)14:00 ~ 18:00終了予定`) の、日時を除いた残りの時の役割。残りが値に添える
/// 語 (`終了予定` `(予定)` `頃` `まで` など) と記号だけでなければ `None` (値の行ではない。`予備日` `イベント開催`
/// のような語は、前置きの対象の時ではないことを示しうる)。役割は、終わりの語 (`終了` `完了` `まで`) だけなら
/// 終わり、始まりの語 (`開始` `より` `から`) だけなら始まり、ほかは決めない (`Some(None)`)。
pub(crate) fn value_rest_role(rest: &str) -> Option<Option<TimeRole>> {
    const WORDS: &[(&str, Option<TimeRole>)] = &[
        ("終了予定", Some(TimeRole::End)),
        ("完了予定", Some(TimeRole::End)),
        ("開始予定", Some(TimeRole::Start)),
        ("終了未定", None),
        ("終了", Some(TimeRole::End)),
        ("完了", Some(TimeRole::End)),
        ("開始", Some(TimeRole::Start)),
        ("予定", None),
        ("未定", None),
        ("頃", None),
        ("ごろ", None),
        ("まで", Some(TimeRole::End)),
        ("迄", Some(TimeRole::End)),
        ("より", Some(TimeRole::Start)),
        ("から", Some(TimeRole::Start)),
        ("日本時間", None),
        ("です", None),
    ];
    let mut rest: String = rest
        .chars()
        .filter(|ch| !ch.is_whitespace() && !"・•･‐-*◦()[]【】「」『』、,:~※".contains(*ch))
        .collect();
    let mut roles: Vec<TimeRole> = Vec::new();
    'words: while !rest.is_empty() {
        for (word, role) in WORDS {
            if let Some(after) = rest.strip_prefix(word) {
                roles.extend(*role);
                rest = after.to_string();
                continue 'words;
            }
        }
        return None;
    }
    Some(match roles.first() {
        Some(first) if roles.iter().all(|role| role == first) => Some(*first),
        _ => None,
    })
}

/// 「項目名 値」の項目名になる語か (期間・日時などで終わる短い語)。
pub(crate) fn is_time_label(label: &str) -> bool {
    let label = label.trim();
    !label.is_empty()
        && label.chars().count() <= 16
        && !label.contains('。')
        && (time_role(label).is_some_and(|role| role != TimeRole::Eligibility)
            || is_change_label(label))
}

/// 変更の前後を表す項目名 (`変更前` `変更後` `延長後`)。
pub(crate) fn is_change_label(label: &str) -> bool {
    ["変更前", "変更後", "延長前", "延長後", "修正前", "修正後"]
        .iter()
        .any(|word| label.trim().ends_with(word))
}

/// 参照の語 (メンテナンス「後」「中」など。その名詞句はメンテナンスそのものではなく、その前後を指す)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reference {
    After,
    Before,
    During,
}

/// 名詞句の末尾の参照の語。
pub(crate) fn reference_of(text: &str) -> Option<Reference> {
    let text = text.trim_end();
    if is_change_label(text) {
        // `変更前` `延長後` は前後の参照ではなく、変更の前後の値の項目名。
        return None;
    }
    if time_role(text).is_some() {
        // `日時` `日 時` `期間` は時の項目名。末尾の `時` を「メンテナンス時」のような参照と
        // 取り違えない (`開始時` `終了時` は時の項目名ではないので、今までどおり参照のまま)。
        return None;
    }
    const AFTER: &[&str] = &[
        "終了後",
        "明け",
        "後",
        "以降",
        "以後",
        "直後",
        "完了後",
        "終了直後",
        "あけ",
    ];
    const BEFORE: &[&str] = &["前", "以前", "直前", "開始前", "まで"];
    const DURING: &[&str] = &["中", "期間中", "時", "の際", "際", "時間中", "作業中"];
    if AFTER.iter().any(|word| text.ends_with(word)) {
        return Some(Reference::After);
    }
    if BEFORE.iter().any(|word| text.ends_with(word)) {
        return Some(Reference::Before);
    }
    if DURING.iter().any(|word| text.ends_with(word)) && !text.ends_with("実施中") {
        return Some(Reference::During);
    }
    None
}

/// 名詞句に含まれる動作の語 (`メンテナンス延長` の `延長`、`メンテナンス終了` の `終了`)。
pub(crate) fn actions_in(text: &str) -> Vec<Action> {
    const WORDS: &[(&str, Action)] = &[
        ("実施", Action::Execute),
        ("開始", Action::Start),
        ("終了", Action::End),
        ("完了", Action::End),
        ("延長", Action::Extend),
        ("継続", Action::Extend),
        ("延期", Action::Postpone),
        ("中止", Action::Cancel),
        ("見送り", Action::Cancel),
        ("取りやめ", Action::Cancel),
        ("再開", Action::Resume),
        ("予定", Action::Plan),
        ("変更", Action::Change),
    ];
    let mut found: Vec<(usize, Action)> = WORDS
        .iter()
        .filter_map(|(word, action)| text.find(word).map(|at| (at, *action)))
        .collect();
    found.sort_by_key(|(at, _)| *at);
    found.into_iter().map(|(_, action)| action).collect()
}

/// メンテナンスではない対象の種類 (名詞句の後ろの語ほど優先する)。
pub(crate) fn period_kind(text: &str) -> Option<PeriodKind> {
    period_kind_with_end(text).map(|(_, kind)| kind)
}

/// 種類と、それを決めた語の末尾の位置。
pub(crate) fn period_kind_with_end(text: &str) -> Option<(usize, PeriodKind)> {
    const WORDS: &[(&str, PeriodKind)] = &[
        ("ガチャ", PeriodKind::Gacha),
        ("召喚", PeriodKind::Gacha),
        ("跳躍", PeriodKind::Gacha),
        ("祈願", PeriodKind::Gacha),
        ("調律", PeriodKind::Gacha),
        ("スカウト", PeriodKind::Gacha),
        ("ピックアップ", PeriodKind::Gacha),
        ("変調", PeriodKind::Gacha),
        ("集音", PeriodKind::Gacha),
        ("集音(イベント)", PeriodKind::Gacha),
        ("イベント", PeriodKind::Event),
        ("クエスト開催", PeriodKind::Event),
        ("解放", PeriodKind::Event),
        ("開放", PeriodKind::Event),
        ("公開", PeriodKind::Event),
        ("総力戦", PeriodKind::Event),
        ("討伐", PeriodKind::Event),
        ("ランキング", PeriodKind::Event),
        ("レイド", PeriodKind::Event),
        ("大会", PeriodKind::Event),
        ("予告番組", PeriodKind::Broadcast),
        ("公式番組", PeriodKind::Broadcast),
        ("特別番組", PeriodKind::Broadcast),
        ("特番", PeriodKind::Broadcast),
        ("生番組", PeriodKind::Broadcast),
        ("生放送", PeriodKind::Broadcast),
        ("生配信", PeriodKind::Broadcast),
        ("ライブ配信", PeriodKind::Broadcast),
        ("配信番組", PeriodKind::Broadcast),
        ("番組配信", PeriodKind::Broadcast),
        ("放送日時", PeriodKind::Broadcast),
        ("キャンペーン", PeriodKind::Campaign),
        ("ミッション", PeriodKind::Campaign),
        ("ログインボーナス", PeriodKind::Campaign),
        ("ログボ", PeriodKind::Campaign),
        ("投票", PeriodKind::Campaign),
        ("販売", PeriodKind::Sale),
        ("ショップ", PeriodKind::Sale),
        ("パック", PeriodKind::Sale),
        ("セール", PeriodKind::Sale),
        ("商品", PeriodKind::Sale),
        ("価格", PeriodKind::Sale),
        ("購入", PeriodKind::Sale),
        ("発売", PeriodKind::Sale),
        ("SALE", PeriodKind::Sale),
        ("受け取り", PeriodKind::Claim),
        ("受取", PeriodKind::Claim),
        ("受け取", PeriodKind::Claim),
        ("配布", PeriodKind::Claim),
        ("補填", PeriodKind::Claim),
        ("補てん", PeriodKind::Claim),
        ("補償", PeriodKind::Claim),
        ("お詫び", PeriodKind::Claim),
        ("交換", PeriodKind::Claim),
        ("プレゼント", PeriodKind::Claim),
        ("報酬", PeriodKind::Claim),
        ("シリアルコード", PeriodKind::Claim),
        ("使用期限", PeriodKind::Other),
        ("有効期限", PeriodKind::Other),
        ("有効期間", PeriodKind::Other),
        ("事前ダウンロード", PeriodKind::Other),
        ("事前DL", PeriodKind::Other),
        // 「ガチャ開催期間」「ログインボーナスの開催」では開催の対象を優先する。
        ("開催", PeriodKind::Event),
    ];
    let mut best: Option<(usize, PeriodKind)> = None;
    for (word, kind) in WORDS {
        if let Some(at) = text.rfind(word) {
            let end = at + word.len();
            if *word == "開催"
                && let Some((subject_end, _)) = best
                && subject_end <= at
                && matches!(text[subject_end..at].trim(), "" | "の" | "」" | "』")
            {
                continue;
            }
            // 後ろの語ほど優先 (同じ位置なら長い語)。
            if best.is_none_or(|(best_end, _)| end > best_end) {
                best = Some((end, *kind));
            }
        }
    }
    best
}

/// 種類の強さ。「開催」だけで決めたイベントは、見出しなどの手がかりで上書きしてよい。
pub(crate) fn is_generic_kind(text: &str, kind: PeriodKind) -> bool {
    kind == PeriodKind::Event
        && !text.contains("イベント")
        && !text.contains("総力戦")
        && !text.contains("ランキング")
}

/// 対象 (プラットフォーム) の名前を拾う。`全プラットフォーム` は `None` (全体) として返す。
pub(crate) fn scope_names(text: &str) -> Vec<Option<String>> {
    let mut out: Vec<Option<String>> = Vec::new();
    for word in [
        "全プラットフォーム",
        "すべてのプラットフォーム",
        "全てのプラットフォーム",
        "全サーバー",
        "全環境",
    ] {
        if text.contains(word) {
            out.push(None);
        }
    }
    // `〇〇版` を拾う。版の前の英数字・カタカナ・空白をさかのぼる。
    let mut search = 0;
    while let Some(found) = text[search..].find('版') {
        let at = search + found;
        search = at + '版'.len_utf8();
        let before = &text[..at];
        let mut start = at;
        for (index, ch) in before.char_indices().rev() {
            if ch.is_ascii_alphanumeric()
                || ch == ' '
                || ('\u{30a1}'..='\u{30fa}').contains(&ch)
                || matches!(ch, 'ー' | '/' | '.')
            {
                start = index;
            } else {
                break;
            }
        }
        let name = text[start..search]
            .trim()
            .trim_start_matches(|ch: char| !ch.is_alphanumeric());
        let core = name.trim_end_matches('版').trim();
        // 表記の空白は 1 つにそろえる (`GAMES PLAYER版` `iOS GAMES STORE版`)。
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        if core.chars().count() < 2 || core.chars().all(|ch| ch.is_ascii_digit() || ch == '.') {
            continue;
        }
        if !is_platform(core) {
            continue;
        }
        if !out.iter().any(|known| known.as_deref() == Some(&name)) {
            out.push(Some(name));
        }
    }
    out
}

fn is_platform(core: &str) -> bool {
    const WORDS: &[&str] = &[
        "PC",
        "ブラウザ",
        "PLAYER",
        "Android",
        "iOS",
        "iPhone",
        "App Store",
        "AppStore",
        "Google Play",
        "GooglePlay",
        "SP",
        "クラウド",
        "スマートフォン",
        "スマホ",
        "Steam",
        "PS5",
        "PS4",
        "Switch",
        "Mac",
        "Windows",
        "Xbox",
        "STORE",
        "DMM",
    ];
    WORDS.iter().any(|word| core.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_roles_and_kinds() {
        assert_eq!(time_role("メンテナンス終了時間"), Some(TimeRole::End));
        assert_eq!(time_role("メンテナンス実施日時"), Some(TimeRole::Window));
        // 項目名は見た目をそろえるために中に空白を入れることがある。
        assert_eq!(time_role("日 時"), Some(TimeRole::Window));
        assert_eq!(time_role("期 間"), Some(TimeRole::Window));
        assert_eq!(time_role("対 象"), Some(TimeRole::Eligibility));
        assert_eq!(time_role("内 容"), None);
        // 時の項目名は、末尾の `時` を参照と取り違えない。`開始時` `終了時` は参照のまま。
        assert_eq!(reference_of("日 時"), None);
        assert_eq!(reference_of("日時"), None);
        assert_eq!(reference_of("期間"), None);
        assert_eq!(reference_of("メンテナンス時"), Some(Reference::During));
        assert_eq!(reference_of("開始時"), Some(Reference::During));
        assert_eq!(reference_of("終了時"), Some(Reference::During));
        assert_eq!(time_role("アップデート開始日時"), Some(TimeRole::Start));
        assert_eq!(time_role("受取期限"), Some(TimeRole::Deadline));
        assert_eq!(time_role("補償対象"), Some(TimeRole::Eligibility));
        assert_eq!(period_kind("受け取り期間"), Some(PeriodKind::Claim));
        assert_eq!(period_kind("ピックアップガチャ"), Some(PeriodKind::Gacha));
        assert_eq!(period_kind("記念パック販売"), Some(PeriodKind::Sale));
        assert_eq!(period_kind("ガチャの証交換所"), Some(PeriodKind::Claim));
        assert_eq!(reference_of("メンテナンス終了後"), Some(Reference::After));
        assert_eq!(reference_of("メンテナンス中"), Some(Reference::During));
        assert_eq!(reference_of("メンテナンス"), None);
        assert_eq!(
            actions_in("メンテナンス延長終了"),
            vec![Action::Extend, Action::End]
        );
    }

    #[test]
    fn reads_words_that_point_to_times_below() {
        assert_eq!(cataphoric_role("以下の日時"), Some(TimeRole::Window));
        assert_eq!(cataphoric_role("下記日程"), Some(TimeRole::Window));
        assert_eq!(cataphoric_role("次の時間帯"), Some(TimeRole::Window));
        assert_eq!(cataphoric_role("以下のとおり"), Some(TimeRole::Window));
        assert_eq!(cataphoric_role("下記の終了日時"), Some(TimeRole::End));
        // 時ではないもの・予定の中身を指しうるものは読まない。
        assert_eq!(cataphoric_role("以下の内容"), None);
        assert_eq!(cataphoric_role("以下の期限"), None);
        assert_eq!(cataphoric_role("以下の予定"), None);
        assert_eq!(cataphoric_role("次のメンテナンス"), None);
        assert_eq!(cataphoric_role("日時"), None);
        assert!(mentions_cataphora(
            "以下の期間で、イベントを開催いたします。"
        ));
        assert!(mentions_cataphora("下記の開催期間にて行います。"));
        assert!(!mentions_cataphora("以下の不具合を修正いたしました。"));
    }

    #[test]
    fn reads_words_beside_a_value() {
        assert_eq!(value_rest_role(""), Some(None));
        assert_eq!(value_rest_role("終了予定"), Some(Some(TimeRole::End)));
        assert_eq!(value_rest_role(" (予定)"), Some(None));
        assert_eq!(value_rest_role("頃まで"), Some(Some(TimeRole::End)));
        assert_eq!(value_rest_role("より"), Some(Some(TimeRole::Start)));
        assert_eq!(value_rest_role("・"), Some(None));
        // 始まりと終わりの語が両方あれば決めない。
        assert_eq!(value_rest_role("開始 終了予定"), Some(None));
        // ほかのものを名指しする語があれば値の行ではない。
        assert_eq!(value_rest_role(" 予備日"), None);
        assert_eq!(value_rest_role(" イベント開催"), None);
        assert_eq!(
            value_rest_role(" ※終了時間は前後する場合がございます"),
            None
        );
    }

    #[test]
    fn finds_platforms() {
        assert_eq!(
            scope_names("・Android版:11月6日 / SPクラウド版 / iOS GAMES STORE版"),
            vec![
                Some("Android版".to_string()),
                Some("SPクラウド版".to_string()),
                Some("iOS GAMES STORE版".to_string())
            ]
        );
        assert_eq!(scope_names("全プラットフォーム"), vec![None]);
        assert!(scope_names("第2版の資料").is_empty());
    }
}

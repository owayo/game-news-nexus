//! 文の読み (`Reading`)。節ごとに「対象・動作・述べ方・日時」の組にする。
//!
//! 形態素解析で読む [`from_parse`] と、比べるための正規表現だけの読み [`baseline`] がある。
//! どちらも同じ `Reading` を返し、後ろの結び付け (`facts`) は共通。

use std::ops::Range;

use gnn_core::schedule::PeriodKind;

use crate::clause::{Chunk, ChunkKind, Clause, Marker, Mood, Parse, Relation, Tense};
use crate::lexicon::{self, Action, TimeRole};
use crate::temporal::{Temporal, TemporalKind};

/// 読みの対象。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetKind {
    /// メンテナンス (`update` はアップデートの語で、停止を伴うかは文脈で決める)。
    Maint { update: bool },
    /// メンテナンスではない対象 (イベント・販売・受け取りなど)。`generic` は「開催」だけで決めた種類。
    Other { kind: PeriodKind, generic: bool },
    /// 対象を書かずに「時」だけを書いた名詞 (`終了は` `終了時間は` `所要時間は`)。
    Role(TimeRole),
    /// 書かれていない。
    None,
}

/// 1 つの節の読み。
#[derive(Debug, Clone)]
pub(crate) struct Reading {
    /// 対象の名詞 (文の中の番号。同じ名詞を指す読みは 1 つの記述にまとめる)。
    pub target: Option<usize>,
    pub target_text: String,
    /// 対象の名詞を修飾する名詞 (`iOS版・Android版のメンテナンス` の `iOS版・Android版`)。対象の名前を拾う。
    pub scope_text: String,
    pub kind: TargetKind,
    /// 対象の「時」の役割 (`メンテナンスの終了予定は` の `終了`)。
    pub role: Option<TimeRole>,
    pub action: Option<Action>,
    pub negated: bool,
    pub mood: Mood,
    pub tense: Tense,
    pub relation: ReadingRelation,
    /// 日時 (単位の日時の番号と、付いた助詞)。
    pub times: Vec<(usize, Marker)>,
    /// `times` のうち、述語ではなく対象の名詞の修飾に係る日時 (`17:00終了予定のメンテナンス` の 17:00、
    /// `11月12日のメンテナンス` の 11/12) と、修飾する名詞の動作 (`終了予定` なら終了と予定。日時が直接
    /// 名詞に係るときは空)。述語の時ではないので、延長・変更の文では変更する前のメンテナンスの時として読む。
    pub modifier_times: Vec<(usize, Vec<Action>)>,
    /// `未定` と書かれている。
    pub undecided: bool,
    /// 文の範囲 (単位の文字列)。
    pub span: Range<usize>,
    /// 対象の名詞に付いた修飾 (`実施中の` `予定していた` などの名詞の修飾の語)。
    pub modifier_actions: Vec<Action>,
    /// 対象の名詞を主語・目的語・主題として受ける述語の動作 (修飾節の名詞が、主節で何をされたか)。
    pub governor_action: Option<Action>,
    /// その述語の塊 (文の中の番号)。
    pub governor_pred: Option<usize>,
    /// この読みの述語の塊 (文の中の番号。述語のない名詞句の読みは `None`)。
    pub pred: Option<usize>,
    /// 述語のない名詞句の読み (見出し・題名・`1月5日 14:00~17:00 メンテナンス`)。
    pub nominal: bool,
    /// 対象の名詞が文の最後の名詞 (`〇11月6日に行った臨時メンテナンス` のような名詞句の見出し)。
    pub phrase_head: bool,
    /// 対象の分からない名詞が主語・目的語として書かれている (`審査が完了し` `対応を実施`)。
    /// その節は書かれた名詞について述べているので、見出しや前の文の対象を受け継がない。
    pub foreign_subject: bool,
    /// 後ろの行に書いた時を指す語 (`以下の日時にて` `下記日程で` `以下のとおり`)。述語に係る名詞か、
    /// 対象の名詞を修飾する名詞から読む (比べるための正規表現だけの読みでは読まない)。
    pub cataphora: Option<Cataphora>,
    /// 述語のない名詞句で、対象の名詞が `の` で修飾する先の、メンテナンスではない対象の種類
    /// (`メンテナンス延長のお詫び` `メンテナンス延長のご協力のお詫び` のお詫び = 受け取り)。その名詞句は
    /// 修飾する先の対象 (お詫び・補填) のことを書いていて、メンテナンスについて述べていない。
    pub owner: Option<PeriodKind>,
}

/// 後ろの行に書いた時を指す語。前置きの文 (`下記の日程にて、メンテナンスを実施いたします。`) の次の
/// 日時だけの行 (`11月12日(木)14:00 ~ 18:00終了予定`) は、その文の対象の時。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cataphora {
    /// 指す語 (`以下の日時` `下記日程` `以下のとおり`)。
    pub phrase: String,
    /// 指す時の役割。語の役割 (`以下の日時` は時間帯) を助詞で決め直す (`以下の日時まで` は終わり、
    /// `以下の日時より` は始まり)。
    pub role: TimeRole,
}

/// 節の関係 (結び付けで使う分だけ)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadingRelation {
    /// 主節・続く節 (言い切る)。
    Main,
    /// 名詞を修飾する節 (`予定していたメンテナンス`)。
    Relative,
    /// 条件・時・理由の従属節。
    Subordinate,
}

/// 名詞句の意味。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NounSense {
    pub kind: TargetKind,
    /// `メンテナンス後` `メンテナンス中` のような、メンテナンスの前後を指す語。
    pub reference: bool,
}

/// 名詞句の意味。後ろの語ほど主 (`メンテナンス延長のお詫び` はお詫び、`補填の受け取り期間` は受け取り)。
pub(crate) fn noun_sense(text: &str) -> NounSense {
    let reference = lexicon::reference_of(text).is_some();
    let maint_at = text.rfind("メンテ").map(|at| at + "メンテ".len());
    let update_at = ["アップデート", "バージョンアップ"]
        .iter()
        .filter_map(|word| text.rfind(word).map(|at| at + word.len()))
        .max();
    let maint_end = maint_at.max(update_at);
    let target = match (maint_end, lexicon::period_kind_with_end(text)) {
        (maint, Some((end, kind))) if maint.is_none_or(|at| end > at) => TargetKind::Other {
            kind,
            generic: lexicon::is_generic_kind(text, kind),
        },
        (Some(_), _) => TargetKind::Maint {
            update: maint_at.is_none(),
        },
        (None, _) => match lexicon::time_role(text) {
            Some(role) => TargetKind::Role(role),
            None => TargetKind::None,
        },
    };
    NounSense {
        kind: target,
        reference,
    }
}

/// 形態素解析の読みから、節ごとの読みを作る。
pub(crate) fn from_parse(parse: &Parse, span: Range<usize>) -> Vec<Reading> {
    if parse.clauses.is_empty() {
        return nominal_readings(parse, span);
    }
    let moved = coordinate_times(parse);
    parse
        .clauses
        .iter()
        .map(|clause| read_clause(parse, clause, &moved, span.clone()))
        .collect()
}

fn read_clause(
    parse: &Parse,
    clause: &Clause,
    moved: &[(usize, usize)],
    span: Range<usize>,
) -> Reading {
    let relation = match clause.relation {
        Relation::Main | Relation::Coordinate(_) => ReadingRelation::Main,
        Relation::Relative(_) => ReadingRelation::Relative,
        Relation::Condition | Relation::Cause => ReadingRelation::Subordinate,
    };
    let target = clause_target(parse, clause);
    let target_text = target
        .index
        .map_or("", |index| parse.chunks[index].bare.as_str());
    let mut times = ClauseTimes::from_predicate(parse, clause, moved);
    if relation != ReadingRelation::Relative {
        for noun in target.index.into_iter().chain(target.role_noun) {
            times.add_modifiers(parse, noun);
        }
    }

    let (action, tense, undecided) = read_predicate(parse, clause, target_text);
    // どこにも係らない名詞 (`〇11月6日に行った臨時メンテナンス` の `臨時メンテナンス`)。
    let phrase_head = target.index.is_some_and(|chunk| {
        parse.heads[chunk].is_none() && parse.chunks[chunk].kind == ChunkKind::Noun
    });
    // 後ろの行に書いた時を指す語。`以下の日時にて` は述語に係り、`以下のとおりメンテナンスを` の
    // `とおり` は対象の名詞に係る。
    let cataphora = clause
        .args
        .iter()
        .copied()
        .chain(
            target
                .index
                .into_iter()
                .flat_map(|chunk| parse.modifiers(chunk)),
        )
        .find_map(|chunk| cataphora_of(parse, chunk));
    Reading {
        target: target.index,
        target_text: target_text.to_owned(),
        scope_text: clause_scope(parse, clause, target.index),
        kind: target.kind,
        role: target.role,
        action,
        negated: clause.negated,
        mood: clause.mood,
        tense,
        relation,
        times: times.all,
        modifier_times: times.modifiers,
        modifier_actions: times.actions,
        undecided,
        span,
        governor_action: target.index.and_then(|chunk| governor_action(parse, chunk)),
        governor_pred: target.index.and_then(|chunk| governor_pred(parse, chunk)),
        pred: Some(clause.pred),
        nominal: false,
        phrase_head,
        foreign_subject: target.foreign_subject,
        cataphora,
        owner: None,
    }
}

fn read_predicate(
    parse: &Parse,
    clause: &Clause,
    target_text: &str,
) -> (Option<Action>, Tense, bool) {
    let pred = &parse.chunks[clause.pred];
    let pred_undecided = pred.copula && pred.text.contains("未定");
    let undecided = pred_undecided
        || clause
            .args
            .iter()
            .any(|&arg| parse.chunks[arg].text.ends_with("未定"));
    let progressive = pred.copula && pred.text.ends_with('中');
    let action = if progressive && lexicon::has_maintenance(&pred.text) {
        Some(Action::Execute)
    } else if pred_undecided {
        None
    } else if (clause.action == Some(Action::Plan) && pred.lemma == "開催")
        || (pred.lemma == "決定" && target_text.ends_with("開催"))
    {
        // 「予定どおり開催」は開催の表明。「予定」だけでメンテナンスの予告にしない。
        Some(Action::Hold)
    } else {
        clause.action
    };
    let tense = if progressive {
        Tense::Progressive
    } else {
        clause.tense
    };
    (action, tense, undecided)
}

fn clause_scope(parse: &Parse, clause: &Clause, target: Option<usize>) -> String {
    let mut scope_text = target.map_or(String::new(), |chunk| noun_modifiers(parse, chunk));
    // 主題・主語に書かれた対象の名前 (`Android版は引き続きメンテナンスを実施しております` の `Android版は`)。
    for &arg in &clause.args {
        let chunk = &parse.chunks[arg];
        if Some(arg) != target
            && chunk.kind == ChunkKind::Noun
            && matches!(
                chunk.marker(),
                Marker::Wa | Marker::Ga | Marker::Mo | Marker::Topic
            )
            && lexicon::scope_names(&chunk.bare)
                .iter()
                .any(Option::is_some)
        {
            if !scope_text.is_empty() {
                scope_text.push('・');
            }
            scope_text.push_str(&chunk.bare);
        }
    }
    scope_text
}

/// 節の対象と、対象の「開始」「終了」などを別の名詞で示している場合の係り先。
struct ClauseTarget {
    index: Option<usize>,
    kind: TargetKind,
    role: Option<TimeRole>,
    role_noun: Option<usize>,
    foreign_subject: bool,
}

impl TargetKind {
    fn priority(self) -> u8 {
        match self {
            Self::Maint { .. } => 3,
            Self::Other { .. } => 2,
            Self::Role(_) => 1,
            Self::None => 0,
        }
    }
}

/// 同じ種類なら、述語そのもの、修飾節が係る名詞、述語に近い名詞の順に優先する。
fn target_candidates(parse: &Parse, clause: &Clause) -> Vec<(usize, NounSense)> {
    let pred = &parse.chunks[clause.pred];
    let mut candidates = Vec::new();
    let mut add = |index: usize| {
        candidates.push((index, noun_sense(&parse.chunks[index].bare)));
    };
    // `メンテナンス中です` `メンテナンス実施予定です` は述語そのものが対象。
    if pred.copula && lexicon::has_maintenance(&pred.text) {
        add(clause.pred);
    }
    if let Relation::Relative(noun) = clause.relation {
        add(noun);
    }
    for &arg in clause.args.iter().rev() {
        let chunk = &parse.chunks[arg];
        if chunk.kind != ChunkKind::Noun {
            continue;
        }
        let marker = chunk.marker();
        if is_target_marker(marker)
            || (marker == Marker::No
                && (pred.copula || parse.chunks.get(arg + 1).is_some_and(Chunk::is_pred)))
        {
            add(arg);
        }
    }
    candidates
}

fn is_target_marker(marker: Marker) -> bool {
    matches!(
        marker,
        Marker::Ga | Marker::Wa | Marker::Mo | Marker::Wo | Marker::Topic | Marker::None
    )
}

/// 述語と組み合わせて対象を決める。元の名詞の意味は、役割や主語の判定にも使う。
fn resolve_candidate(
    parse: &Parse,
    clause: &Clause,
    index: usize,
    mut sense: NounSense,
) -> (usize, NounSense) {
    let chunk = &parse.chunks[index];
    // 「イベントの後編を開始」では「後編」を修飾するイベント名を対象にする。
    if clause.action == Some(Action::Start)
        && matches!(chunk.bare.as_str(), "前編" | "後編")
        && chunk.marker() == Marker::Wo
        && let Some(event) = parse.modifiers(index).find_map(|noun| {
            let modifier = &parse.chunks[noun];
            if modifier.marker() != Marker::No {
                return None;
            }
            let sense = noun_sense(&modifier.bare);
            matches!(sense.kind, TargetKind::Other { .. }).then_some((noun, sense))
        })
    {
        return event;
    }
    // 「クエスト」は作品名や更新の説明にもある。「～を開催」の目的語のときだけ補う。
    if sense.kind == TargetKind::None
        && parse.chunks[clause.pred].lemma == "開催"
        && chunk.bare.contains("クエスト")
        && chunk.marker() == Marker::Wo
    {
        sense.kind = TargetKind::Other {
            kind: PeriodKind::Event,
            generic: false,
        };
    }
    (index, sense)
}

fn is_foreign_subject(parse: &Parse, clause: &Clause, index: usize, sense: NounSense) -> bool {
    let chunk = &parse.chunks[index];
    if chunk.kind != ChunkKind::Noun || sense.kind != TargetKind::None || sense.reference {
        return false;
    }
    let subject = match chunk.marker() {
        Marker::Ga | Marker::Wa | Marker::Wo | Marker::Mo => true,
        Marker::Ni => clause.relation == Relation::Relative(index),
        _ => false,
    };
    subject && chunk.bare.chars().count() >= 2
}

fn clause_target(parse: &Parse, clause: &Clause) -> ClauseTarget {
    let candidates = target_candidates(parse, clause);
    let mut index = None;
    let mut kind = TargetKind::None;
    for &(noun, sense) in &candidates {
        let (candidate, sense) = resolve_candidate(parse, clause, noun, sense);
        if sense.reference && candidate != clause.pred {
            continue;
        }
        if sense.kind.priority() > kind.priority() {
            index = Some(candidate);
            kind = sense.kind;
        }
    }

    let Some(mut noun) = index else {
        return ClauseTarget {
            index: None,
            kind: TargetKind::None,
            role: None,
            role_noun: None,
            foreign_subject: candidates
                .iter()
                .any(|&(index, sense)| is_foreign_subject(parse, clause, index, sense)),
        };
    };

    let role = match kind {
        TargetKind::Role(role) => {
            // `メンテナンスの終了予定は` なら、終了を残して対象をメンテナンスに戻す。
            if let Some((index, target_kind)) = parse.modifiers(noun).rev().find_map(|modifier| {
                let chunk = &parse.chunks[modifier];
                let sense = noun_sense(&chunk.bare);
                (chunk.kind == ChunkKind::Noun
                    && !sense.reference
                    && matches!(
                        sense.kind,
                        TargetKind::Maint { .. } | TargetKind::Other { .. }
                    ))
                .then_some((modifier, sense.kind))
            }) {
                noun = index;
                kind = target_kind;
            }
            Some(role)
        }
        _ if noun != clause.pred => lexicon::time_role(&parse.chunks[noun].bare),
        _ => None,
    };
    let role_noun = candidates
        .iter()
        .find_map(|&(index, sense)| match sense.kind {
            TargetKind::Role(role) if index != noun => Some((index, role)),
            _ => None,
        });
    ClauseTarget {
        index: Some(noun),
        kind,
        role: role.or(role_noun.map(|(_, role)| role)),
        role_noun: role_noun.map(|(index, _)| index),
        foreign_subject: false,
    }
}

/// 動作の分からない連用・て形の節から、続く述語に渡す日時 (`ログインしてお受け取りください`)。
fn coordinate_times(parse: &Parse) -> Vec<(usize, usize)> {
    let mut moved: Vec<(usize, usize)> = Vec::new();
    for clause in &parse.clauses {
        if let Relation::Coordinate(next) = clause.relation
            && clause.action.is_none()
        {
            for &arg in &clause.args {
                if parse.chunks[arg].kind == ChunkKind::Temporal {
                    moved.push((arg, next));
                }
            }
        }
    }
    moved
}

/// 述語に係る日時を先に集め、そこに含まれなかった日時だけを修飾語の日時として記録する。
#[derive(Default)]
struct ClauseTimes {
    all: Vec<(usize, Marker)>,
    modifiers: Vec<(usize, Vec<Action>)>,
    actions: Vec<Action>,
}

impl ClauseTimes {
    fn from_predicate(parse: &Parse, clause: &Clause, moved: &[(usize, usize)]) -> Self {
        let mut times = Self::default();
        for &arg in &clause.args {
            if parse.chunks[arg].kind == ChunkKind::Temporal
                && !moved.iter().any(|&(source, _)| source == arg)
            {
                times.push(&parse.chunks[arg], None);
            }
        }
        for &(arg, next) in moved {
            if next == clause.pred {
                times.push(&parse.chunks[arg], None);
            }
        }
        // 述語そのものが日時 (`17時です`)。
        let pred = &parse.chunks[clause.pred];
        if pred.is_pred() {
            times.push(pred, None);
        }
        times
    }

    fn push(&mut self, chunk: &Chunk, modifier: Option<&[Action]>) {
        let Some(temporal) = chunk.temporal else {
            return;
        };
        if self.all.iter().any(|&(index, _)| index == temporal) {
            return;
        }
        self.all.push((temporal, chunk.marker()));
        if let Some(actions) = modifier {
            self.modifiers.push((temporal, actions.to_vec()));
        }
    }

    fn add_modifiers(&mut self, parse: &Parse, noun: usize) {
        for modifier in parse.modifiers(noun) {
            let chunk = &parse.chunks[modifier];
            match chunk.kind {
                ChunkKind::Temporal => self.push(chunk, Some(&[])),
                ChunkKind::Noun => {
                    // `実施中のメンテナンス` `予定のメンテナンス`。`現在の臨時メンテナンス` も
                    // 行っている途中 (`現在のメンテナンス予定` は除く)。
                    let mut actions = lexicon::actions_in(&chunk.bare);
                    if chunk.bare.ends_with('中')
                        || (chunk.bare == "現在" && !parse.chunks[noun].bare.contains("予定"))
                    {
                        actions.push(Action::Execute);
                    }
                    self.actions.extend_from_slice(&actions);
                    for inner in parse.modifiers(modifier) {
                        let time = &parse.chunks[inner];
                        if time.kind == ChunkKind::Temporal {
                            self.push(time, Some(&actions));
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// 述語のない名詞句 (見出し・題名・値の行) の、メンテナンスの名詞。
fn nominal_readings(parse: &Parse, span: Range<usize>) -> Vec<Reading> {
    let mut out = Vec::new();
    for (index, chunk) in parse.chunks.iter().enumerate() {
        if chunk.kind != ChunkKind::Noun {
            continue;
        }
        let sense = noun_sense(&chunk.bare);
        // アップデートの語だけの名詞句 (`アップデートのお知らせ`) はメンテナンスとして読まない。
        if sense.reference || !matches!(sense.kind, TargetKind::Maint { update: false }) {
            continue;
        }
        if matches!(
            chunk.marker(),
            Marker::Cause | Marker::CauseAdn | Marker::Ni | Marker::De | Marker::Nite
        ) {
            continue;
        }
        let mut times = Vec::new();
        for modifier in parse.modifiers(index) {
            let modifier_chunk = &parse.chunks[modifier];
            if let Some(temporal) = modifier_chunk.temporal {
                times.push((temporal, modifier_chunk.marker()));
            }
        }
        let actions = lexicon::actions_in(&chunk.bare);
        out.push(Reading {
            target: Some(index),
            target_text: chunk.text.clone(),
            scope_text: noun_modifiers(parse, index),
            kind: sense.kind,
            role: lexicon::time_role(&chunk.bare),
            action: actions
                .iter()
                .copied()
                .rfind(|action| *action != Action::Plan),
            negated: false,
            mood: if actions.contains(&Action::Plan) {
                Mood::Plan
            } else {
                Mood::Assert
            },
            tense: Tense::Present,
            relation: ReadingRelation::Main,
            times,
            // 述語のない名詞句は、名詞に係る日時がそのまま記述の時 (`11/12 14:00~17:00 メンテナンス`)。
            modifier_times: Vec::new(),
            undecided: chunk.bare.ends_with("未定"),
            span: span.clone(),
            modifier_actions: if actions.contains(&Action::Extend) {
                vec![Action::Extend]
            } else {
                Vec::new()
            },
            governor_action: None,
            governor_pred: None,
            pred: None,
            nominal: true,
            phrase_head: false,
            foreign_subject: false,
            cataphora: None,
            owner: owner_kind(parse, index),
        });
    }
    out
}

/// 名詞の塊が `の` で修飾する先の、メンテナンスではない対象の名詞の種類 (`メンテナンス延長のお詫び` の
/// お詫び = 受け取り)。対象の分からない名詞 (`メンテナンス延長のご協力のお詫び` の ご協力) は、その先まで
/// たどる。時の名詞 (`メンテナンスの終了予定`) やメンテナンスの名詞を修飾しているなら `None`。
fn owner_kind(parse: &Parse, chunk: usize) -> Option<PeriodKind> {
    let mut current = chunk;
    // 修飾の連なりは短い。係り先が輪になっていても止まるよう、たどる数を限る。
    for _ in 0..4 {
        if parse.chunks[current].marker() != Marker::No {
            return None;
        }
        let head = parse.heads[current]?;
        if parse.chunks[head].kind != ChunkKind::Noun {
            return None;
        }
        match noun_sense(&parse.chunks[head].bare).kind {
            TargetKind::Other { kind, .. } => return Some(kind),
            TargetKind::None => current = head,
            TargetKind::Maint { .. } | TargetKind::Role(_) => return None,
        }
    }
    None
}

/// 名詞の塊が、後ろの行に書いた時を指す語か (`以下の` `下記の` `次の` が `の` で係る時の名詞 (`以下の日時`)、
/// `下記日程` のような 1 語、`以下のとおり`)。
fn cataphora_of(parse: &Parse, chunk: usize) -> Option<Cataphora> {
    let noun = &parse.chunks[chunk];
    if noun.kind != ChunkKind::Noun {
        return None;
    }
    let pointer = parse
        .modifiers(chunk)
        .map(|modifier| &parse.chunks[modifier])
        .find(|modifier| modifier.kind == ChunkKind::Noun && modifier.marker() == Marker::No);
    let phrase = match pointer {
        Some(pointer) => format!("{}の{}", pointer.bare, noun.bare),
        None => noun.bare.clone(),
    };
    let role = lexicon::cataphoric_role(&phrase)?;
    let role = match noun.marker() {
        Marker::Made | Marker::Madeni | Marker::Upto => TimeRole::End,
        Marker::Yori | Marker::Kara => TimeRole::Start,
        _ => role,
    };
    Some(Cataphora { phrase, role })
}

/// 名詞を修飾する名詞を、修飾の修飾までたどってつなぐ (`iOS版・Android版の` の `iOS版` と `Android版`)。
/// `の` で係る名詞と、並べた名詞 (助詞のない名詞) だけをたどる。
fn noun_modifiers(parse: &Parse, noun: usize) -> String {
    let mut found: Vec<usize> = Vec::new();
    let mut stack = vec![noun];
    while let Some(current) = stack.pop() {
        for modifier in parse.modifiers(current) {
            let chunk = &parse.chunks[modifier];
            if chunk.kind == ChunkKind::Noun
                && matches!(chunk.marker(), Marker::No | Marker::None)
                && found.len() < 8
                && !found.contains(&modifier)
            {
                found.push(modifier);
                stack.push(modifier);
            }
        }
    }
    // 書かれた順にする。
    found.sort_unstable();
    found
        .iter()
        .map(|&index| parse.chunks[index].bare.as_str())
        .collect::<Vec<_>>()
        .join("・")
}

/// 名詞の塊を主語・目的語・主題として受ける述語の動作。
fn governor_action(parse: &Parse, chunk: usize) -> Option<Action> {
    let chunk_ref = &parse.chunks[chunk];
    if chunk_ref.kind == ChunkKind::Pred {
        return parse
            .clauses
            .iter()
            .find(|clause| clause.pred == chunk)
            .and_then(|clause| clause.action);
    }
    if !is_target_marker(chunk_ref.marker()) {
        return None;
    }
    let head = parse.heads[chunk]?;
    let clause = parse.clauses.iter().find(|clause| clause.pred == head)?;
    if matches!(
        clause.mood,
        Mood::Condition | Mood::Possibility | Mood::Request
    ) {
        return None;
    }
    clause.action
}

/// 名詞の塊を主語・目的語・主題として受ける述語の塊。
fn governor_pred(parse: &Parse, chunk: usize) -> Option<usize> {
    let chunk_ref = &parse.chunks[chunk];
    if chunk_ref.is_pred() || !is_target_marker(chunk_ref.marker()) {
        return None;
    }
    let head = parse.heads[chunk]?;
    parse.chunks[head].is_pred().then_some(head)
}

/// 比べるための読み: 正規表現と語の一覧だけで読む (形態素解析を使わない)。
///
/// 日時から前向きに最初の動作の語を探し、文にメンテナンスの語があればメンテナンスの記述とする。
/// 否定は文の中の「ません」「ない」、過去は「ました」「した」の有無で決める。
pub(crate) fn baseline(text: &str, span: Range<usize>, temporals: &[Temporal]) -> Vec<Reading> {
    let sentence = &text[span.clone()];
    let maint = lexicon::has_maintenance(sentence);
    let kind = if maint {
        TargetKind::Maint { update: false }
    } else if let Some(kind) = lexicon::period_kind(sentence) {
        TargetKind::Other {
            kind,
            generic: lexicon::is_generic_kind(sentence, kind),
        }
    } else if lexicon::has_update(sentence) {
        TargetKind::Maint { update: true }
    } else {
        TargetKind::None
    };
    const WORDS: &[(&str, Action)] = &[
        ("実施", Action::Execute),
        ("行", Action::Execute),
        ("開始", Action::Start),
        ("終了", Action::End),
        ("完了", Action::End),
        ("延長", Action::Extend),
        ("延期", Action::Postpone),
        ("中止", Action::Cancel),
        ("予定", Action::Plan),
        ("開催", Action::Hold),
        ("販売", Action::Sell),
        ("受け取", Action::Distribute),
        ("配布", Action::Distribute),
    ];
    let first_action = |from: usize| -> Option<(usize, Action)> {
        WORDS
            .iter()
            .filter_map(|(word, action)| {
                text[from..span.end]
                    .find(word)
                    .map(|at| (from + at, *action))
            })
            .min_by_key(|(at, _)| *at)
    };
    let tail_flags = |from: usize| {
        let tail = &text[from..span.end];
        let negated = tail.contains("ません") || tail.contains("ない");
        let past = tail.contains("ました") || tail.contains("した");
        (negated, past)
    };
    let reading = |action: Option<(usize, Action)>, times, mood, undecided| {
        let (negated, past) = action.map_or((false, false), |(at, _)| tail_flags(at));
        let action = action.map(|(_, action)| action);
        Reading {
            target: Some(0),
            target_text: sentence.to_string(),
            scope_text: String::new(),
            kind,
            role: None,
            action,
            negated,
            mood,
            tense: if past { Tense::Past } else { Tense::Present },
            relation: ReadingRelation::Main,
            times,
            modifier_times: Vec::new(),
            undecided,
            span: span.clone(),
            modifier_actions: Vec::new(),
            governor_action: action,
            governor_pred: None,
            pred: None,
            nominal: false,
            phrase_head: false,
            foreign_subject: false,
            cataphora: None,
            owner: None,
        }
    };
    let mut out = Vec::new();
    for (index, temporal) in temporals
        .iter()
        .enumerate()
        .filter(|(_, temporal)| temporal.span.start >= span.start && temporal.span.end <= span.end)
    {
        let action = first_action(temporal.span.end);
        let marker = marker_after(text, temporal.span.end);
        let mood = if sentence.contains("予定") {
            Mood::Plan
        } else {
            Mood::Assert
        };
        let undecided = matches!(
            temporal.kind,
            TemporalKind::Range {
                end: crate::temporal::RangeEnd::Undecided,
                ..
            }
        );
        out.push(reading(action, vec![(index, marker)], mood, undecided));
    }
    if out.is_empty()
        && maint
        && let Some(action) = first_action(span.start)
    {
        out.push(reading(
            Some(action),
            Vec::new(),
            Mood::Assert,
            sentence.contains("未定"),
        ));
    }
    out
}

/// 日時の直後の助詞 (比べるための読みで使う)。
fn marker_after(text: &str, at: usize) -> Marker {
    let rest = text[at..].trim_start();
    for (word, marker) in [
        ("より", Marker::Yori),
        ("から", Marker::Kara),
        ("までに", Marker::Madeni),
        ("まで", Marker::Made),
        ("をもちまして", Marker::Upto),
        ("をもって", Marker::Upto),
        ("に", Marker::Ni),
        ("の", Marker::No),
        ("を", Marker::Wo),
    ] {
        if rest.starts_with(word) {
            return marker;
        }
    }
    Marker::None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read<const N: usize>(text: &str) -> [Reading; N] {
        let text = crate::normalize::normalize(text);
        let span = 0..text.len();
        let temporals = crate::temporal::scan(&text);
        let parse = crate::clause::parse(
            &mut crate::dict::analyzer(),
            &text,
            span.clone(),
            &temporals,
        );
        from_parse(&parse, span)
            .try_into()
            .unwrap_or_else(|readings| panic!("{text} の読みが {N} 件ではない: {readings:?}"))
    }

    #[test]
    fn target_priority_breaks_ties_by_proximity_to_the_predicate() {
        let [reading] = read("メンテナンスもイベントも延期します。");
        assert_eq!(reading.target_text, "メンテナンス");
        let [reading] = read("イベントもガチャも延期します。");
        assert_eq!(reading.target_text, "ガチャ");
    }

    #[test]
    fn time_role_keeps_the_noun_it_describes() {
        let [reading] = read("メンテナンスの終了予定は17:00です。");
        assert_eq!(reading.target_text, "メンテナンス");
        assert_eq!(reading.role, Some(TimeRole::End));
        assert_eq!(reading.times, [(0, Marker::None)]);
    }

    #[test]
    fn extension_keeps_the_previous_end_as_a_modifier() {
        let [reading] = read("17:00終了予定のメンテナンスを19:00まで延長いたします。");
        assert_eq!(reading.action, Some(Action::Extend));
        assert_eq!(reading.times, [(1, Marker::Made), (0, Marker::None)]);
        assert_eq!(
            reading.modifier_times,
            [(0, vec![Action::End, Action::Plan])]
        );
    }

    #[test]
    fn deadline_moves_to_the_following_request_only() {
        let [login, claim] = read("11月12日までにログインしてお受け取りください。");
        assert!(login.times.is_empty());
        assert_eq!(claim.action, Some(Action::Distribute));
        assert_eq!(claim.times, [(0, Marker::Madeni)]);
    }

    #[test]
    fn date_in_a_heading_belongs_directly_to_the_maintenance() {
        let [reading] = read("11月12日の定期メンテナンス");
        assert!(reading.nominal);
        assert_eq!(reading.times, [(0, Marker::No)]);
        assert!(reading.modifier_times.is_empty());
    }

    #[test]
    fn senses_nouns() {
        assert!(matches!(
            noun_sense("定期メンテナンス").kind,
            TargetKind::Maint { update: false }
        ));
        assert!(noun_sense("メンテナンス終了後").reference);
        assert!(matches!(
            noun_sense("メンテナンス延長のお詫び").kind,
            TargetKind::Other {
                kind: PeriodKind::Claim,
                ..
            }
        ));
        assert!(matches!(
            noun_sense("アップデート").kind,
            TargetKind::Maint { update: true }
        ));
        assert_eq!(noun_sense("終了時間").kind, TargetKind::Role(TimeRole::End));
    }
}

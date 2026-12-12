//! 検索用の正規化と一致箇所の強調を同じ記事で測る。実行方法は docs/benchmarks/search.md。

use std::hint::black_box;
use std::time::Instant;

use gnn_core::text::{find_matches, mark_html, normalize};

fn measure<T>(name: &str, count: usize, run: impl Fn() -> T) {
    print!("{name},{count}");
    for trial in 0..9 {
        let start = Instant::now();
        for _ in 0..count {
            black_box(run());
        }
        let elapsed = start.elapsed();
        if trial >= 2 {
            print!(",{:.3}", elapsed.as_secs_f64() * 1000.0);
        }
    }
    println!();
}

fn main() {
    let title = "定期メンテナンスのお知らせ（１２月１０日）";
    let line = "12月10日 14:00 から定期メンテナンスを実施します。限定ｶﾞﾁｬの終了時刻も変更します。";
    let text = line.repeat(100);
    let html = format!("<p>{line}<br>最新情報は<a href=\"/news\">こちら</a>。</p>").repeat(100);
    let query = " メンテナンス ";
    let ascii = "Maintenance notice: December 10, 14:00 UTC. ".repeat(100);

    println!("case,iterations,ms1,ms2,ms3,ms4,ms5,ms6,ms7");
    measure("normalize", 100, || normalize(black_box(&text)));
    measure("title", 20_000, || find_matches(black_box(title), query));
    measure("body", 100, || find_matches(black_box(&text), query));
    measure("html", 100, || mark_html(black_box(&html), query));
    measure("miss", 100, || mark_html(black_box(&html), "未掲載の語"));
    measure("ascii", 100, || find_matches(black_box(&ascii), "utc"));
    let long = "あいうえお".repeat(100_000);
    measure("long", 1, || find_matches(black_box(&long), "お知らせ"));
}

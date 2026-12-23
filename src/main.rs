use std::fmt::Write as _;
use std::{fs, path::Path, time::Instant};
use mesa_draw::{App, Piece};
/// So much code of the screen a model gets, in bytes, and so much of its styles.
const MOST: (usize, usize) = (28_000, 9_000);
/// The same when the words of the user point to some parts of the screen.
const POINTED: (usize, usize) = (12_000, 4_000);
/// The same for a model on the phone, which reads slowly.
const MOST_ON_PHONE: (usize, usize) = (7_000, 2_500);
/// Words that point to nothing on a screen.
const PLAIN_WORDS: [&str; 30] = [
    "add", "all", "and", "app", "are", "can", "change", "from", "give", "have", "here", "into",
    "it's", "like", "look", "make", "more", "move", "now", "please", "put", "screen", "should",
    "that", "the", "them", "this", "use", "want", "with",
];

/// What a model has to know about Draft UI.
const DRAFT_HINT: &str = "[Draft UI]\n\
    The user looks at a live drawing of this app. Mesa makes it directly from the app's code \
    and draws it again as soon as a file is saved. So change the real code, and only that. Do \
    exactly what is asked, with as few steps as possible. The code that draws the screen stands \
    below, copied from the files as they are now: change it right away, and read other places \
    only if something is missing there. Do not build, run or test anything. At the end say in \
    one short sentence what is different now.";


fn context(app: &App, page: &str, asked: &str, on_phone: bool) -> String {
        let values = |name: &str| -> Vec<String> { let mut all: Vec<String> = page.split(name).skip(1).filter_map(|p| p.split('"').next().map(str::to_owned)).collect(); let mut seen = std::collections::HashSet::new(); all.retain(|x| seen.insert(x.clone())); all };
        let places = values("data-src=\""); let classes: Vec<String> = values("class=\"").iter().flat_map(|c| c.split(' ').map(str::to_owned).collect::<Vec<_>>()).collect();
        let (code, styles) = app.seen(&places, &classes);
        let words = pointing_words(asked);
        let (code, points) = nearest_first(code, |piece| score(piece, &words));
        // The styles of the parts that are meant count too.
        let meant: String = code[..points.min(3)]
            .iter()
            .map(|piece| piece.text.as_str())
            .collect();
        let (styles, styled) = nearest_first(styles, |piece| {
            let class = piece.name.trim_start_matches('.');
            let class = class
                .split([' ', '.', ':', '>', ','])
                .next()
                .unwrap_or(class);
            let is_meant = !class.is_empty() && meant.contains(&format!("\"{class}"));
            2 * score(piece, &words) + usize::from(is_meant)
        });
        let most = match (on_phone, points) {
            (true, _) => MOST_ON_PHONE,
            (false, 0) => MOST,
            (false, _) => POINTED,
        };
        let mut text = DRAFT_HINT.to_owned();
        text.push_str("\n\nWhat draws the screen now:\n");
        let all = points == 0;
        put_pieces(
            &mut text,
            &code,
            if all { code.len() } else { points },
            most.0,
        );
        if !styles.is_empty() {
            text.push_str("\nIts styles:\n");
            put_pieces(
                &mut text,
                &styles,
                if all { styles.len() } else { styled },
                most.1,
            );
        }
        text
}
/// The words of a question that can stand for a part of the screen.
fn pointing_words(asked: &str) -> Vec<String> {
    let words = asked.split(|c: char| !c.is_alphanumeric() && c != '\'');
    let words = words.map(|word| word.trim_matches('\'').to_lowercase());
    let mut words: Vec<String> = words
        .filter(|word| word.chars().count() > 2 && !PLAIN_WORDS.contains(&word.as_str()))
        // "buttons" is `button` in the code.
        .map(|word| match word.strip_suffix('s') {
            Some(one) if one.len() > 3 && !one.ends_with('s') => one.to_owned(),
            _ => word,
        })
        .collect();
    words.sort_unstable();
    words.dedup();
    words
}

/// How well `piece` fits the words: its name counts most.
fn score(piece: &Piece, words: &[String]) -> usize {
    let name = piece.name.to_lowercase();
    let text = piece.text.to_lowercase();
    let fits = |word: &String| {
        4 * usize::from(name.contains(word.as_str())) + text.matches(word.as_str()).take(3).count()
    };
    words.iter().map(fits).sum()
}

/// The best first, and how many of them fit at all. Equal ones stay in their order.
fn nearest_first(pieces: Vec<Piece>, fit: impl Fn(&Piece) -> usize) -> (Vec<Piece>, usize) {
    let mut scored: Vec<(usize, Piece)> = pieces.into_iter().map(|one| (fit(&one), one)).collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    let fitting = scored.iter().take_while(|(score, _)| *score > 0).count();
    (
        scored.into_iter().map(|(_, piece)| piece).collect(),
        fitting,
    )
}

/// Write the first `count` of `pieces` with their places. Those that take more than `most`
/// bytes, and all others, are only named.
fn put_pieces(text: &mut String, pieces: &[Piece], count: usize, most: usize) {
    let mut left = most;
    let mut named = Vec::new();
    for (at, piece) in pieces.iter().enumerate() {
        if at >= count || piece.text.len() > left {
            named.push(piece);
            continue;
        }
        left -= piece.text.len();
        let Piece { path, from, to, .. } = piece;
        let _ = writeln!(
            text,
            "\n{path}, lines {from} to {to}:\n```\n{}\n```",
            piece.text
        );
    }
    if named.is_empty() {
        return;
    }
    text.push_str("\nAlso there, not copied, with the line where it starts:\n");
    named.sort_by(|a, b| (&a.path, a.from).cmp(&(&b.path, b.from)));
    for of_file in named.chunk_by(|a, b| a.path == b.path) {
        let names = of_file
            .iter()
            .map(|one| format!("{} {}", one.name, one.from));
        let names: Vec<String> = names.collect();
        let _ = writeln!(text, "{}: {}", of_file[0].path, names.join(", "));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect(); let root = Path::new(&args[0]); let mode = args.get(1).map_or("", String::as_str);
    let began = Instant::now(); let mut app = App::open(root).unwrap(); app.set_clock(1_766_512_800_000, 180); eprintln!("read in {:?}, {} unclear", began.elapsed(), app.unclear.len()); for u in &app.unclear { println!("{}:{} {}", u.path, u.line, u.why) }
    let began = Instant::now(); let page = app.page(); eprintln!("drawn in {:?}, {} bytes", began.elapsed(), page.len()); fs::write("/tmp/draw.html", &page).unwrap(); fs::write("/tmp/draw.css", app.styles()).unwrap();
    println!("ready"); let mut time = 1000;
    for line in std::io::stdin().lines().map_while(Result::ok) {
        if let Some(ask) = line.strip_prefix("!ctx ") { let page = fs::read_to_string("/tmp/draw.html").unwrap(); fs::write("/tmp/ctx.txt", context(&app, &page, ask, mode == "phone")).unwrap(); println!("done"); continue }
        if line == "!unclear" { app.refresh(); println!("{}", app.unclear.iter().map(|u| format!("{}:{} {}", u.path, u.line, u.why)).collect::<Vec<_>>().join(" ; ")); continue }
        let mut words = line.splitn(2, ' '); let numbers: Vec<usize> = words.next().unwrap_or("").split(',').filter_map(|n| n.parse().ok()).collect();
        if app.refresh() { eprintln!("read again"); fs::write("/tmp/draw.css", app.styles()).unwrap(); }
        let began = Instant::now(); time += 100; app.set_time(time); app.act(&numbers, words.next().unwrap_or("")); time += 1000; app.set_time(time); let page = app.page(); eprintln!("{numbers:?}: {:?}, {} bytes", began.elapsed(), page.len());
        fs::write("/tmp/draw.html", &page).unwrap(); println!("done");
    }
    for (what, n) in app.missing().iter().take(70) { eprint!("{what}×{n}  ") } eprintln!();
}

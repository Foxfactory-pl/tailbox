//! Search latency on a synthetic 100 000-message index (DESIGN.md §1.4: p95 ≤ 20 ms).
//!
//! Run in a local terminal from the repository root: `cargo bench -p tailbox-store`.
//!
//! The database is generated deterministically and cached under
//! `target/tailbox-bench/` so later runs skip the build (delete the file to rebuild).
//! Before the criterion groups run, every query is executed 200 times in a plain loop
//! and p50 / p95 / max are printed as a Markdown table, followed by a verdict against
//! the 20 ms budget. Set `TAILBOX_BENCH_STRICT=1` to make a missed budget panic.
#![allow(clippy::print_stdout, missing_docs)] // a bench reports on stdout

use criterion::{Criterion, criterion_group, criterion_main};
use std::hint::black_box;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tailbox_core::{AccountId, IndexDoc, MessageId, SearchIndex, SearchQuery, Term, Timestamp};
use tailbox_store::Store;

const MESSAGES: u32 = 100_000;
const BATCH: u32 = 25_000;
const RUNS: usize = 200;
const LIMIT: u32 = 50;
const BUDGET: Duration = Duration::from_millis(20);
/// Bump when the generator or schema changes, so a stale cached DB is not reused.
const DB_VERSION: u32 = 6;
const DAY_MS: i64 = 86_400_000;
/// 2021-01-01T00:00:00Z.
const START_MS: i64 = 1_609_459_200_000;

/// `SplitMix64`: tiny, deterministic, good enough for synthetic data.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).expect("fits")
    }
    /// Zipf-like rank in `0..n`: small ranks are much more likely.
    fn zipf(&mut self, n: usize) -> usize {
        #[allow(clippy::cast_precision_loss)]
        let u = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let idx = (n as f64 * u.powf(3.0)) as usize;
        idx.min(n - 1)
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

const BASE_WORDS: &str = "the and to of a in for is on that with you it this be are at from \
    have not as your we our will can by or an all please meeting project report invoice \
    update team order account payment review offer price delivery contract question answer \
    attached document schedule tomorrow today week month year office client service support \
    product release version issue ticket request access server backup holiday travel budget \
    proposal agenda minutes call notes draft final change deadline status thanks regards hello \
    i w na z do nie się że jest to o jak po co ale albo od za przez dla już tylko jeszcze \
    spotkanie faktura umowa projekt raport zamówienie płatność oferta cena dostawa pytanie \
    odpowiedź załącznik pismo harmonogram jutro dzisiaj tydzień miesiąc rok biuro klient \
    wiadomość pozdrawiam dziękuję prośba zespół termin zmiana wersja zgłoszenie dostęp urlop \
    podróż budżet propozycja notatka szkic gotowe uwagi wtorek środa czwartek piątek sobota \
    niedziela poniedziałek styczeń luty marzec kwiecień maj czerwiec lipiec sierpień wrzesień \
    październik listopad grudzień gżegżółka źdźbło łódź kraków gdańsk wrocław poznań szczecin";

const SYLLABLES: &[&str] = &[
    "ka", "ro", "mi", "ta", "lo", "ne", "su", "pa", "de", "vi", "ga", "zo", "be", "tu", "ri", "fa",
    "no", "le", "si", "ma", "ko", "ra", "te", "wy", "ża", "ło", "ść", "rz", "cz", "ę",
];

const FIRST: &[&str] = &[
    "Jan",
    "Anna",
    "Piotr",
    "Katarzyna",
    "Paweł",
    "Małgorzata",
    "Łukasz",
    "Agnieszka",
    "Michał",
    "Zofia",
    "Grzegorz",
    "Ewa",
    "Tomasz",
    "Joanna",
    "Krzysztof",
    "Magdalena",
    "John",
    "Mary",
    "David",
    "Sarah",
    "Michael",
    "Emma",
    "Robert",
    "Olivia",
];

const LAST: &[&str] = &[
    "Nowak",
    "Kowalski",
    "Wiśniewski",
    "Wójcik",
    "Kowalczyk",
    "Kamiński",
    "Lewandowski",
    "Zieliński",
    "Szymański",
    "Woźniak",
    "Dąbrowski",
    "Kozłowski",
    "Jankowski",
    "Mazur",
    "Smith",
    "Johnson",
    "Brown",
    "Taylor",
    "Wilson",
    "Clarke",
    "Żurawski",
    "Łęcki",
    "Ślusarczyk",
];

const DOMAINS: &[&str] = &[
    "example.pl",
    "firma.com.pl",
    "poczta.pl",
    "example.com",
    "corp.example",
    "uni.edu.pl",
];

const FILES: &[&str] = &[
    "faktura.pdf",
    "umowa.docx",
    "raport_q3.xlsx",
    "zdjęcie.jpg",
    "invoice.pdf",
    "slides.pptx",
    "harmonogram.ods",
    "notes.txt",
    "backup.zip",
    "skan_dowodu.png",
];

fn vocabulary() -> Vec<String> {
    let mut words: Vec<String> = BASE_WORDS.split_whitespace().map(String::from).collect();
    let mut rng = Rng(42);
    while words.len() < 4_000 {
        let n = 2 + rng.below(3);
        let w: String = (0..n)
            .map(|_| SYLLABLES[rng.below(SYLLABLES.len())])
            .collect();
        if !words.contains(&w) {
            words.push(w);
        }
    }
    words
}

fn person(rng: &mut Rng) -> String {
    let first = FIRST[rng.below(FIRST.len())];
    let last = LAST[rng.below(LAST.len())];
    let domain = DOMAINS[rng.below(DOMAINS.len())];
    format!(
        "{first} {last} <{}.{}@{domain}>",
        first.to_lowercase(),
        last.to_lowercase()
    )
}

fn sentence(rng: &mut Rng, vocab: &[String], words: usize) -> String {
    let mut out = String::with_capacity(words * 8);
    for i in 0..words {
        if i > 0 {
            out.push(' ');
        }
        // A fixed bigram in ~2 % of positions gives the phrase query something to find.
        if rng.chance(2) {
            out.push_str("faktura korygująca");
        } else {
            out.push_str(&vocab[rng.zipf(vocab.len())]);
        }
    }
    out
}

fn generate(uid: u32, vocab: &[String]) -> IndexDoc {
    let mut rng = Rng(u64::from(uid).wrapping_mul(0x2545_f491_4f6c_dd1d));
    let has_attachments = rng.chance(20);
    let subject_len = 3 + rng.below(6);
    let body_len = 50 + rng.below(151);
    IndexDoc {
        id: MessageId::new(AccountId::new("bench"), "INBOX", 1, uid),
        from: person(&mut rng),
        to: person(&mut rng),
        subject: sentence(&mut rng, vocab, subject_len),
        body: sentence(&mut rng, vocab, body_len),
        attachment_names: if has_attachments {
            FILES[rng.below(FILES.len())].to_string()
        } else {
            String::new()
        },
        // Spread over ~5 years, roughly in uid order like a real mailbox.
        date: Timestamp(START_MS + i64::from(uid) * (5 * 365 * DAY_MS / i64::from(MESSAGES))),
        has_attachments,
    }
}

fn db_path() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"),
        PathBuf::from,
    );
    target
        .join("tailbox-bench")
        .join(format!("search-100k-v{DB_VERSION}.db"))
}

/// Open the cached benchmark database, building it first when missing or incomplete.
fn open_db() -> Store {
    let path = db_path();
    let complete = path.with_extension("complete");
    if !complete.exists() {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("bench dir");
        for suffix in ["", "-wal", "-shm"] {
            let mut p = path.clone().into_os_string();
            p.push(suffix);
            let _ = std::fs::remove_file(p);
        }
        let store = Store::open(&path).expect("open bench db");
        let vocab = vocabulary();
        let started = Instant::now();
        for start in (1..=MESSAGES).step_by(BATCH as usize) {
            let docs: Vec<IndexDoc> = (start..start + BATCH)
                .map(|uid| generate(uid, &vocab))
                .collect();
            store.index_many(&docs).expect("index batch");
        }
        println!(
            "index build: {MESSAGES} messages in {:.2?}",
            started.elapsed()
        );
        drop(store);
        std::fs::write(&complete, b"").expect("marker");
    }
    let size = std::fs::metadata(&path).map_or(0, |m| m.len());
    println!(
        "db: {} ({:.1} MiB), SQLite {}",
        path.display(),
        f64::from(u32::try_from(size / 1024).unwrap_or(u32::MAX)) / 1024.0,
        rusqlite::version()
    );
    Store::open(&path).expect("open bench db")
}

fn word(w: &str) -> Term {
    Term::Word(w.to_string())
}

#[allow(clippy::too_many_lines)] // one entry per query in the mix
fn queries(vocab: &[String]) -> Vec<(&'static str, SearchQuery)> {
    let q = SearchQuery::default;
    let rare = vocab[3_900].clone();
    vec![
        (
            "common word: `faktura`",
            SearchQuery {
                terms: vec![word("faktura")],
                ..q()
            },
        ),
        (
            "very common word: `the`",
            SearchQuery {
                terms: vec![word("the")],
                ..q()
            },
        ),
        (
            "rare word (rank 3900)",
            SearchQuery {
                terms: vec![Term::Word(rare)],
                ..q()
            },
        ),
        (
            "two words: `spotkanie jutro`",
            SearchQuery {
                terms: vec![word("spotkanie"), word("jutro")],
                ..q()
            },
        ),
        (
            "phrase: `\"faktura korygująca\"`",
            SearchQuery {
                terms: vec![Term::Phrase("faktura korygująca".into())],
                ..q()
            },
        ),
        (
            "`from:kowalski`",
            SearchQuery {
                from: vec![word("kowalski")],
                ..q()
            },
        ),
        (
            "`subject:raport`",
            SearchQuery {
                subject: vec![word("raport")],
                ..q()
            },
        ),
        (
            "`has:attachment umowa`",
            SearchQuery {
                terms: vec![word("umowa")],
                has_attachment: true,
                ..q()
            },
        ),
        (
            "date range (1 year) + `budżet`",
            SearchQuery {
                terms: vec![word("budżet")],
                after: Some(Timestamp(START_MS + 365 * DAY_MS)),
                before: Some(Timestamp(START_MS + 2 * 365 * DAY_MS)),
                ..q()
            },
        ),
        (
            "diacritics stripped: `wiadomosc`",
            SearchQuery {
                terms: vec![word("wiadomosc")],
                ..q()
            },
        ),
        (
            "prefix as you type: `spo`",
            SearchQuery {
                terms: vec![word("spo")],
                ..q()
            },
        ),
        (
            "prefix as you type: `kar`",
            SearchQuery {
                terms: vec![word("kar")],
                ..q()
            },
        ),
        (
            "prefix 4 chars: `fakt`",
            SearchQuery {
                terms: vec![word("fakt")],
                ..q()
            },
        ),
        (
            "single letter: `s` (exact token)",
            SearchQuery {
                terms: vec![word("s")],
                ..q()
            },
        ),
        (
            "filter only: `has:attachment`",
            SearchQuery {
                has_attachment: true,
                ..q()
            },
        ),
    ]
}

fn percentile(sorted: &[Duration], p: usize) -> Duration {
    sorted[(sorted.len() * p / 100).min(sorted.len() - 1)]
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Plain-loop latency report (p50 / p95 / max over `RUNS` runs per query).
fn report(store: &Store, queries: &[(&str, SearchQuery)]) {
    println!("\n| query | hits | p50 (ms) | p95 (ms) | max (ms) |\n|---|---:|---:|---:|---:|");
    let mut worst = Duration::ZERO;
    for (name, q) in queries {
        let hits = store.search(q, LIMIT).expect("search").len();
        for _ in 0..10 {
            black_box(store.search(q, LIMIT).expect("search"));
        }
        let mut times: Vec<Duration> = (0..RUNS)
            .map(|_| {
                let t = Instant::now();
                black_box(store.search(q, LIMIT).expect("search"));
                t.elapsed()
            })
            .collect();
        times.sort_unstable();
        let p95 = percentile(&times, 95);
        worst = worst.max(p95);
        println!(
            "| {name} | {hits} | {:.2} | {:.2} | {:.2} |",
            ms(percentile(&times, 50)),
            ms(p95),
            ms(times[times.len() - 1])
        );
    }
    let ok = worst <= BUDGET;
    println!(
        "\nworst p95 {:.2} ms, budget {} ms: {}\n",
        ms(worst),
        BUDGET.as_millis(),
        if ok { "PASS" } else { "FAIL" }
    );
    assert!(
        ok || std::env::var_os("TAILBOX_BENCH_STRICT").is_none(),
        "search p95 budget missed"
    );
}

fn bench(c: &mut Criterion) {
    let store = open_db();
    let queries = queries(&vocabulary());
    report(&store, &queries);
    let mut group = c.benchmark_group("search_100k");
    group
        .sample_size(50)
        .measurement_time(Duration::from_secs(2));
    for (name, q) in &queries {
        group.bench_function(*name, |b| b.iter(|| store.search(black_box(q), LIMIT)));
    }
    group.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);

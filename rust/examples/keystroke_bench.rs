//! Times picker-style searches (prefix mode) against the real index, the work
//! done on every keystroke. Run: cargo run --release --example keystroke_bench
use std::time::Instant;
use ghosthunter::{config::db_path, search::search, store::Store};

fn main() {
    let store = Store::open(&db_path().to_string_lossy()).expect("open index");
    let typed = "vision pro one year later";
    let prefixes: Vec<&str> = (1..=typed.len()).map(|i| &typed[..i]).collect();
    for p in &prefixes { search(&store, p, 50, true); } // warm up
    let rounds = 20;
    let start = Instant::now();
    for _ in 0..rounds { for p in &prefixes { search(&store, p, 50, true); } }
    let per = start.elapsed().as_secs_f64() * 1000.0 / (rounds * prefixes.len()) as f64;
    println!("rust: {per:.2} ms per keystroke search");
}

//! Storage-only benchmark driver for scripts/bench/session_read.py.
use std::{env, fs, hint::black_box, time::Instant};
use ulnclaw::{provider::Message, session::sqlite::SqliteSessionStore};

fn main() {
    let args: Vec<_> = env::args().collect();
    let store = SqliteSessionStore::open(&args[1]).unwrap();
    let fixture: Vec<Message> = serde_json::from_slice(&fs::read(&args[2]).unwrap()).unwrap();
    for id in ["other", "target"] {
        store.create_named_session(id, "cli", None, None).unwrap();
        for msg in &fixture {
            store.append_message(id, msg).unwrap();
        }
    }
    assert!(store.load_messages("missing").unwrap().is_empty());
    let expected: serde_json::Value = serde_json::from_slice(&fs::read(&args[2]).unwrap()).unwrap();
    assert_eq!(
        serde_json::to_value(store.load_messages("target").unwrap()).unwrap(),
        expected
    );
    let iterations: usize = args[3].parse().unwrap();
    let batch = || {
        let start = Instant::now();
        for _ in 0..iterations {
            black_box(store.load_messages("target").unwrap());
        }
        start.elapsed().as_secs_f64() * 1e6 / iterations as f64
    };
    batch();
    let times: Vec<_> = (0..7).map(|_| batch()).collect();
    println!("{}", serde_json::to_string(&times).unwrap());
}

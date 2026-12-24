use bench::{BLOCK_BYTES, call, pad};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::Deserialize;
use serde_json::Value;
use solana_rpc_router::app::compress::{Coding, Open};
use solana_rpc_router::app::methods::routes;
use solana_rpc_router::app::scan::{Envelope, envelope, first, split};
use solana_rpc_router::app::table::Table;
use solana_rpc_router::app::types::{Backend, Hook, Route};
use std::collections::{BTreeMap, HashMap};
use std::hint::black_box;
use std::io::{Read, Write};
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

const SAMPLES: usize = 9;
const SAMPLE_TIME: Duration = Duration::from_millis(50);
const EVICTIONS: &[(&str, usize)] = &[("L1 evicted", 256 << 10), ("L1 and L2 evicted", 8 << 20)];
const COLD_ROUNDS: usize = 2000;
const COLD_BATCH: usize = 8;
const LINE: usize = 64;
const KEY: &str = "vines1vzrYbzLMRdu58ou5XTby4qAqVRLmqo36NKPTg";
const LEVELS: RangeInclusive<u32> = 1..=6;
const TAILS: &[usize] = &[1, 40, u16::MAX as usize];
const MEGABYTE: f64 = 1e6;
const NANOS: f64 = 1e9;
const FALLBACK: Route = Route {
    backend: Backend::Agave,
    hook: Hook::None,
};

#[derive(Deserialize)]
struct Call<'a> {
    method: &'a str,
}

fn main() {
    let bodies = bodies();
    let routes = routes(&BTreeMap::new(), false);
    let table = Table::new(&routes, FALLBACK).expect("route table");
    let hashed: HashMap<String, Route> = routes.clone().into_iter().collect();
    let names: Vec<String> = routes.keys().cloned().collect();
    verify(&bodies, &routes, &table);

    println!(
        "{:<34} {:>10} {:>16} {:>14}",
        "extract the method, ns", "scan", "serde borrowed", "serde Value"
    );
    for (name, body) in &bodies {
        let body = body.as_bytes();
        let scan = measure(|| matches!(envelope(black_box(body)), Envelope::Call(_)));
        let borrowed = measure(|| {
            serde_json::from_slice::<Call>(black_box(body))
                .map(|call| call.method.len())
                .ok()
        });
        let value = measure(|| serde_json::from_slice::<Value>(black_box(body)).ok());
        println!(
            "{:<34} {scan:>10.1} {borrowed:>16.1} {value:>14.1}",
            format!("{name}, {} B", body.len())
        );
    }

    println!(
        "\n{:<34} {:>10} {:>16} {:>14}",
        "route lookup, ns", "table", "HashMap", "BTreeMap"
    );
    let per_name = names.len() as f64;
    let hot = [
        measure(|| {
            names
                .iter()
                .map(|name| table.lookup(black_box(name.as_bytes())).backend as usize)
                .sum::<usize>()
        }) / per_name,
        measure(|| {
            names
                .iter()
                .filter_map(|name| hashed.get(black_box(name)))
                .map(|route| route.backend as usize)
                .sum::<usize>()
        }) / per_name,
        measure(|| {
            names
                .iter()
                .filter_map(|name| routes.get(black_box(name)))
                .map(|route| route.backend as usize)
                .sum::<usize>()
        }) / per_name,
    ];
    println!(
        "{:<34} {:>10.1} {:>16.1} {:>14.1}",
        "caches warm", hot[0], hot[1], hot[2]
    );
    for (label, bytes) in EVICTIONS {
        let evictor = vec![1u8; *bytes];
        let empty = cold(&evictor, &names, |_| 0);
        let chilled = [
            cold(&evictor, &names, |name| {
                table.lookup(name.as_bytes()).backend as usize
            }),
            cold(&evictor, &names, |name| {
                hashed.get(name).map_or(0, |route| route.backend as usize)
            }),
            cold(&evictor, &names, |name| {
                routes.get(name).map_or(0, |route| route.backend as usize)
            }),
        ];
        println!(
            "{label:<34} {:>10.1} {:>16.1} {:>14.1}",
            chilled[0] - empty,
            chilled[1] - empty,
            chilled[2] - empty
        );
    }
    #[cfg(feature = "head")]
    index();
    compression();
}

fn compression() {
    let answer = match std::env::var("ANSWER") {
        Ok(path) => std::fs::read(path).expect("answer file"),
        Err(_) => pad(BLOCK_BYTES).into_bytes(),
    };
    for coding in [Coding::Gzip, Coding::Zstd] {
        for plain in [&answer[..1], &answer[..answer.len().min(300)], &answer[..]] {
            let open = Open::new(Some(coding), plain.to_vec()).expect("open stream");
            for length in TAILS {
                let tail = vec![b'7'; *length];
                let whole = [
                    &open.bytes[..],
                    &open.close(tail.clone()).expect("stream end"),
                ]
                .concat();
                let decoded = match coding {
                    Coding::Gzip => gunzip(&whole),
                    Coding::Zstd => zstd::decode_all(&whole[..]).expect("zstd stream"),
                };
                assert!(
                    decoded == [plain, &tail[..]].concat(),
                    "{coding:?} stream of {} and {length} bytes",
                    plain.len()
                );
            }
            assert!(
                open.close(vec![b'7'; u16::MAX as usize + 1]).is_none(),
                "a tail over the limit is refused"
            );
        }
    }

    println!(
        "\n{:<34} {:>10} {:>16} {:>14} {:>14}",
        format!("compress {} B", answer.len()),
        "gzip",
        "gzip MB/s",
        "zstd",
        "zstd MB/s"
    );
    let megabytes = answer.len() as f64 / MEGABYTE;
    for level in LEVELS {
        let sizes = [
            gzip(&answer, level).len(),
            zstd::bulk::compress(&answer, level as i32)
                .expect("zstd level")
                .len(),
        ];
        let nanos = [
            measure(|| gzip(black_box(&answer), level).len()),
            measure(|| {
                zstd::bulk::compress(black_box(&answer), level as i32)
                    .map(|packed| packed.len())
                    .ok()
            }),
        ];
        let [gzip_ratio, zstd_ratio] = sizes.map(|size| answer.len() as f64 / size as f64);
        let [gzip_speed, zstd_speed] = nanos.map(|nanos| megabytes / (nanos / NANOS));
        println!(
            "{:<34} {gzip_ratio:>10.2} {gzip_speed:>16.0} {zstd_ratio:>14.2} {zstd_speed:>14.0}",
            format!("level {level}, ratio")
        );
    }
}

fn gzip(plain: &[u8], level: u32) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::new(level));
    encoder.write_all(plain).expect("gzip write");
    encoder.finish().expect("gzip finish")
}

fn gunzip(packed: &[u8]) -> Vec<u8> {
    let mut plain = Vec::new();
    GzDecoder::new(packed)
        .read_to_end(&mut plain)
        .expect("gzip stream");
    plain
}

#[cfg(feature = "head")]
fn index() {
    use solana_rpc_router::app::head::constants::SIGNATURES_PER_SLOT;
    use solana_rpc_router::app::head::index::Index;

    const SLOTS: u64 = 600;
    const FILL: usize = 8;
    const ALPHABET: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    const SIGNATURE_WORDS: usize = 11;

    let mut state = 1u64;
    let mut signature = || {
        let words = (0..SIGNATURE_WORDS).flat_map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state ^ state >> 29).to_le_bytes()
        });
        words
            .map(|byte| ALPHABET[byte as usize % ALPHABET.len()])
            .collect::<Vec<u8>>()
    };
    let per_slot = SIGNATURES_PER_SLOT / FILL;
    let index = Index::new(SLOTS as usize * SIGNATURES_PER_SLOT);
    let mut stored = Vec::new();
    for slot in 1..=SLOTS {
        for position in 0..per_slot {
            stored.push((signature(), slot, position));
            index.insert(&stored[stored.len() - 1].0, slot, position);
        }
    }
    let strangers: Vec<Vec<u8>> = (0..stored.len()).map(|_| signature()).collect();
    let kept = stored
        .iter()
        .filter(|(signature, slot, position)| {
            index
                .find(signature)
                .any(|found| found == (*slot, *position))
        })
        .count();
    assert!(
        kept * 1000 >= stored.len() * 999,
        "index kept {kept} of {}",
        stored.len()
    );
    assert!(
        stored.iter().all(|(signature, slot, position)| index
            .find(signature)
            .all(|found| found == (*slot, *position))),
        "index returned a wrong place"
    );
    assert!(
        strangers
            .iter()
            .all(|signature| index.find(signature).next().is_none()),
        "index found a stranger"
    );

    let mut turn = 0;
    let hit = measure(|| {
        turn += 1;
        index.find(black_box(&stored[turn % stored.len()].0)).next()
    });
    let miss = measure(|| {
        turn += 1;
        index
            .find(black_box(&strangers[turn % strangers.len()]))
            .next()
    });
    let megabytes = index.bytes() >> 20;
    let share = kept as f64 * 100.0 / stored.len() as f64;
    println!(
        "\nsignature index for {SLOTS} slots, {megabytes} MiB: hit {hit:.1} ns, miss {miss:.1} ns, kept {share:.2}% at {per_slot} signatures per slot"
    );
}

fn bodies() -> Vec<(&'static str, String)> {
    let keys = vec![format!("\"{KEY}\""); 100].join(",");
    let transaction = "A".repeat(1644);
    vec![
        ("getSlot", call(1, "getSlot", "[]")),
        (
            "getAccountInfo",
            call(
                1,
                "getAccountInfo",
                &format!(r#"["{KEY}",{{"encoding":"base64"}}]"#),
            ),
        ),
        (
            "sendTransaction",
            call(
                1,
                "sendTransaction",
                &format!(r#"["{transaction}",{{"encoding":"base64"}}]"#),
            ),
        ),
        (
            "getMultipleAccounts",
            call(1, "getMultipleAccounts", &format!("[[{keys}]]")),
        ),
        (
            "same, method last",
            format!(
                r#"{{"jsonrpc":"2.0","id":1,"params":[[{keys}]],"method":"getMultipleAccounts"}}"#
            ),
        ),
    ]
}

fn measure<T>(mut run: impl FnMut() -> T) -> f64 {
    let mut rounds = 1u64;
    loop {
        let started = Instant::now();
        for _ in 0..rounds {
            black_box(run());
        }
        if started.elapsed() >= SAMPLE_TIME {
            break;
        }
        rounds *= 2;
    }
    let mut samples: Vec<f64> = (0..SAMPLES)
        .map(|_| {
            let started = Instant::now();
            for _ in 0..rounds {
                black_box(run());
            }
            started.elapsed().as_nanos() as f64 / rounds as f64
        })
        .collect();
    samples.sort_by(f64::total_cmp);
    samples[SAMPLES / 2]
}

fn cold(evictor: &[u8], names: &[String], lookup: impl Fn(&str) -> usize) -> f64 {
    let mut samples: Vec<f64> = (0..COLD_ROUNDS)
        .map(|round| {
            black_box(
                evictor
                    .iter()
                    .step_by(LINE)
                    .map(|byte| *byte as usize)
                    .sum::<usize>(),
            );
            black_box(
                names
                    .iter()
                    .map(|name| name.bytes().map(usize::from).sum::<usize>())
                    .sum::<usize>(),
            );
            let mut at = round;
            let started = Instant::now();
            for _ in 0..COLD_BATCH {
                at += 1 + lookup(black_box(names[at % names.len()].as_str()));
            }
            black_box(at);
            started.elapsed().as_nanos() as f64 / COLD_BATCH as f64
        })
        .collect();
    samples.sort_by(f64::total_cmp);
    samples[COLD_ROUNDS / 2]
}

fn verify(bodies: &[(&'static str, String)], routes: &BTreeMap<String, Route>, table: &Table) {
    for (method, route) in routes {
        assert_eq!(table.lookup(method.as_bytes()), *route, "{method}");
        for other in [
            &method[1..],
            &method[..method.len() - 1],
            &format!("{method}x"),
            &method.to_uppercase(),
        ] {
            assert_eq!(
                table.lookup(other.as_bytes()),
                routes.get(other).copied().unwrap_or(FALLBACK),
                "{other}"
            );
        }
    }
    let batch = format!(
        "[{}]",
        bodies
            .iter()
            .map(|(_, body)| body.as_str())
            .collect::<Vec<_>>()
            .join(" ,\n")
    );
    let mut inputs: Vec<String> = bodies.iter().map(|(_, body)| body.clone()).collect();
    inputs.extend(
        [
            "[]",
            "[1]",
            "{}",
            "1",
            "null",
            "\"getSlot\"",
            r#"{"method":1}"#,
            r#"{"a":{"method":"x"},"method":"y"}"#,
            r#" { "id" : [ "]" , { "}" : "\"" } ] , "method" : "z" } "#,
        ]
        .map(String::from),
    );
    inputs.push(batch);
    for input in &inputs {
        for end in 0..=input.len() {
            let bytes = &input.as_bytes()[..end];
            let found = envelope(bytes);
            let elements = split(bytes);
            match serde_json::from_slice::<Value>(bytes) {
                Ok(Value::Object(object)) => match (object.get("method"), found) {
                    (Some(Value::String(expected)), Envelope::Call(method)) => {
                        assert_eq!(expected.as_bytes(), method, "{input}")
                    }
                    (Some(Value::String(_)), _) => panic!("method missed: {input}"),
                    (_, Envelope::Other) => {}
                    (_, _) => panic!("method invented: {input}"),
                },
                Ok(Value::Array(array)) => {
                    assert!(matches!(found, Envelope::Batch), "{input}");
                    match (first(bytes), array.first()) {
                        (Some(element), Some(expected)) => assert_eq!(
                            serde_json::from_slice::<Value>(element).expect("first element"),
                            *expected,
                            "{input}"
                        ),
                        (None, Some(_)) => panic!("first element missed: {input}"),
                        (found, None) => assert!(
                            found.is_none_or(
                                |element| serde_json::from_slice::<Value>(element).is_err()
                            ),
                            "{input}"
                        ),
                    }
                    let elements = elements.expect("batch split");
                    assert_eq!(elements.len(), array.len(), "{input}");
                    for (element, expected) in elements.iter().zip(&array) {
                        assert_eq!(
                            serde_json::from_slice::<Value>(element).expect("batch element"),
                            *expected,
                            "{input}"
                        );
                    }
                }
                Ok(_) => assert!(matches!(found, Envelope::Other), "{input}"),
                Err(_) => {}
            }
        }
    }
}

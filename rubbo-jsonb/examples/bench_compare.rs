#[cfg(feature = "bench-mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::hint::black_box;
use std::time::Instant;
use rubbo_jsonb::{
    decode_from_slice, encode_to_vec, encode_to_vec_into, from_slice, to_vec, to_vec_into,
    JsonbDecode, JsonbEncode,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Serialize, Deserialize, JsonbEncode, JsonbDecode)]
struct User {
    id: i64,
    name: String,
    age: i8,
    score: i16,
    grade: char,
    active: bool,
    balance: f64,
    rating: f32,
}

#[allow(dead_code)]
#[derive(Debug, PartialEq, Deserialize, JsonbDecode)]
struct UserBorrowed<'a> {
    id: i64,
    name: &'a str,
    age: i8,
    score: i16,
    grade: char,
    active: bool,
    balance: f64,
    rating: f32,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, JsonbEncode, JsonbDecode)]
struct Item {
    sku: String,
    qty: i32,
    price: f64,
}

#[allow(dead_code)]
#[derive(Debug, PartialEq, Deserialize, JsonbDecode)]
struct ItemBorrowed<'a> {
    sku: &'a str,
    qty: i32,
    price: f64,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, JsonbEncode, JsonbDecode)]
#[serde(rename_all = "camelCase")]
struct Order {
    order_no: String,
    buyer: User,
    items: Vec<Item>,
    total: f64,
    created_at: i64,
}

#[allow(dead_code)]
#[derive(Debug, PartialEq, Deserialize, JsonbDecode)]
#[serde(rename_all = "camelCase")]
struct OrderBorrowed<'a> {
    order_no: &'a str,
    buyer: UserBorrowed<'a>,
    items: Vec<ItemBorrowed<'a>>,
    total: f64,
    created_at: i64,
}

fn make_user_ascii() -> User {
    User {
        id: 1_234_567_890_123,
        name: "alice_smith".to_string(),
        age: 28,
        score: 950,
        grade: 'A',
        active: true,
        balance: 1234.56,
        rating: 4.75,
    }
}

fn make_user_zh() -> User {
    User {
        id: 1_234_567_890_123,
        name: "张三丰测试用户".to_string(),
        age: 28,
        score: 950,
        grade: '中',
        active: true,
        balance: 1234.56,
        rating: 4.75,
    }
}

fn make_user_list(n: usize) -> Vec<User> {
    (0..n)
        .map(|i| User {
            id: 10_000 + i as i64,
            name: format!("user_{}", i),
            age: (20 + (i % 50)) as i8,
            score: (500 + i) as i16,
            grade: 'A',
            active: (i & 1) == 0,
            balance: 100.5 + i as f64,
            rating: 4.5,
        })
        .collect()
}

fn make_order() -> Order {
    Order {
        order_no: "ORD-2026-12-29-0001".to_string(),
        buyer: make_user_zh(),
        items: (0..10)
            .map(|i| Item {
                sku: format!("SKU-ITEM-00{}", i),
                qty: i + 1,
                price: 19.99 + i as f64,
            })
            .collect(),
        total: 1234.56,
        created_at: 1_700_000_000_123,
    }
}

fn bench<F: FnMut() -> usize>(
    csv: bool,
    key: &str,
    warmup: usize,
    iters: usize,
    size_bytes: usize,
    mut f: F,
) {
    let mut sink = 0usize;
    for _ in 0..warmup {
        sink = sink.wrapping_add(black_box(f()));
    }
    let t0 = Instant::now();
    for _ in 0..iters {
        sink = sink.wrapping_add(black_box(f()));
    }
    let elapsed = t0.elapsed().as_nanos() as f64;
    let ns_per_op = elapsed / iters as f64;
    let ops_per_sec = 1e9 / ns_per_op;
    black_box(sink);

    if csv {
        println!("{},{:.2},{:.0},{}", key, ns_per_op, ops_per_sec, size_bytes);
    } else {
        println!(
            "{:<34} {:>10.1} ns/op  {:>12.0} ops/s  ({} B)",
            key, ns_per_op, ops_per_sec, size_bytes
        );
    }
}

fn main() {
    let csv = std::env::args().any(|a| a == "--csv");

    let u_ascii = make_user_ascii();
    let u_zh = make_user_zh();
    let u_list = make_user_list(100);
    let order = make_order();

    let b_user_ascii = to_vec(&u_ascii).unwrap();
    let b_user_zh = to_vec(&u_zh).unwrap();
    let b_user_list = to_vec(&u_list).unwrap();
    let b_order = to_vec(&order).unwrap();

    // Verify byte-for-byte identity between Serde and Native direct codec
    assert_eq!(encode_to_vec(&u_ascii).unwrap(), b_user_ascii);
    assert_eq!(encode_to_vec(&u_zh).unwrap(), b_user_zh);
    assert_eq!(encode_to_vec(&u_list).unwrap(), b_user_list);
    assert_eq!(encode_to_vec(&order).unwrap(), b_order);
    assert_eq!(decode_from_slice::<User>(&b_user_ascii).unwrap(), u_ascii);
    assert_eq!(decode_from_slice::<User>(&b_user_zh).unwrap(), u_zh);
    assert_eq!(decode_from_slice::<Vec<User>>(&b_user_list).unwrap(), u_list);
    assert_eq!(decode_from_slice::<Order>(&b_order).unwrap(), order);

    let mut reuse_buf = Vec::with_capacity(16384);

    // ---- Serde API (100% standard #[derive(Serialize, Deserialize)]) ----
    bench(csv, "ser_user_ascii", 20_000, 1_000_000, b_user_ascii.len(), || {
        to_vec(black_box(&u_ascii)).unwrap().len()
    });
    bench(csv, "ser_user_ascii_reuse", 20_000, 1_000_000, b_user_ascii.len(), || {
        reuse_buf.clear();
        to_vec_into(black_box(&u_ascii), &mut reuse_buf).unwrap();
        reuse_buf.len()
    });
    bench(csv, "ser_user_ascii_native", 20_000, 1_000_000, b_user_ascii.len(), || {
        encode_to_vec(black_box(&u_ascii)).unwrap().len()
    });
    bench(csv, "ser_user_ascii_native_reuse", 20_000, 1_000_000, b_user_ascii.len(), || {
        reuse_buf.clear();
        encode_to_vec_into(black_box(&u_ascii), &mut reuse_buf).unwrap();
        reuse_buf.len()
    });

    bench(csv, "de_user_ascii", 20_000, 1_000_000, b_user_ascii.len(), || {
        from_slice::<User>(black_box(&b_user_ascii)).unwrap().id as usize
    });
    bench(csv, "de_user_ascii_zerocopy", 20_000, 1_000_000, b_user_ascii.len(), || {
        let u = from_slice::<UserBorrowed>(black_box(&b_user_ascii)).unwrap();
        u.id as usize + u.name.len()
    });
    bench(csv, "de_user_ascii_native", 20_000, 1_000_000, b_user_ascii.len(), || {
        decode_from_slice::<User>(black_box(&b_user_ascii)).unwrap().id as usize
    });
    bench(csv, "de_user_ascii_native_zerocopy", 20_000, 1_000_000, b_user_ascii.len(), || {
        let u = decode_from_slice::<UserBorrowed>(black_box(&b_user_ascii)).unwrap();
        u.id as usize + u.name.len()
    });

    bench(csv, "ser_user_zh", 20_000, 1_000_000, b_user_zh.len(), || {
        to_vec(black_box(&u_zh)).unwrap().len()
    });
    bench(csv, "ser_user_zh_native", 20_000, 1_000_000, b_user_zh.len(), || {
        encode_to_vec(black_box(&u_zh)).unwrap().len()
    });
    bench(csv, "de_user_zh", 20_000, 1_000_000, b_user_zh.len(), || {
        from_slice::<User>(black_box(&b_user_zh)).unwrap().id as usize
    });
    bench(csv, "de_user_zh_native", 20_000, 1_000_000, b_user_zh.len(), || {
        decode_from_slice::<User>(black_box(&b_user_zh)).unwrap().id as usize
    });

    bench(csv, "ser_list100", 500, 20_000, b_user_list.len(), || {
        to_vec(black_box(&u_list)).unwrap().len()
    });
    bench(csv, "ser_list100_reuse", 500, 20_000, b_user_list.len(), || {
        reuse_buf.clear();
        to_vec_into(black_box(&u_list), &mut reuse_buf).unwrap();
        reuse_buf.len()
    });
    bench(csv, "ser_list100_native", 500, 20_000, b_user_list.len(), || {
        encode_to_vec(black_box(&u_list)).unwrap().len()
    });
    bench(csv, "ser_list100_native_reuse", 500, 20_000, b_user_list.len(), || {
        reuse_buf.clear();
        encode_to_vec_into(black_box(&u_list), &mut reuse_buf).unwrap();
        reuse_buf.len()
    });

    bench(csv, "de_list100", 500, 20_000, b_user_list.len(), || {
        from_slice::<Vec<User>>(black_box(&b_user_list)).unwrap().len()
    });
    bench(csv, "de_list100_zerocopy", 500, 20_000, b_user_list.len(), || {
        from_slice::<Vec<UserBorrowed>>(black_box(&b_user_list)).unwrap().len()
    });
    bench(csv, "de_list100_native", 500, 20_000, b_user_list.len(), || {
        decode_from_slice::<Vec<User>>(black_box(&b_user_list)).unwrap().len()
    });
    bench(csv, "de_list100_native_zerocopy", 500, 20_000, b_user_list.len(), || {
        decode_from_slice::<Vec<UserBorrowed>>(black_box(&b_user_list)).unwrap().len()
    });

    bench(csv, "ser_order_nested", 5_000, 200_000, b_order.len(), || {
        to_vec(black_box(&order)).unwrap().len()
    });
    bench(csv, "ser_order_nested_reuse", 5_000, 200_000, b_order.len(), || {
        reuse_buf.clear();
        to_vec_into(black_box(&order), &mut reuse_buf).unwrap();
        reuse_buf.len()
    });
    bench(csv, "ser_order_nested_native", 5_000, 200_000, b_order.len(), || {
        encode_to_vec(black_box(&order)).unwrap().len()
    });
    bench(csv, "ser_order_nested_native_reuse", 5_000, 200_000, b_order.len(), || {
        reuse_buf.clear();
        encode_to_vec_into(black_box(&order), &mut reuse_buf).unwrap();
        reuse_buf.len()
    });

    bench(csv, "de_order_nested", 5_000, 200_000, b_order.len(), || {
        from_slice::<Order>(black_box(&b_order)).unwrap().items.len()
    });
    bench(csv, "de_order_nested_zerocopy", 5_000, 200_000, b_order.len(), || {
        from_slice::<OrderBorrowed>(black_box(&b_order)).unwrap().items.len()
    });
    bench(csv, "de_order_nested_native", 5_000, 200_000, b_order.len(), || {
        decode_from_slice::<Order>(black_box(&b_order)).unwrap().items.len()
    });
    bench(csv, "de_order_nested_native_zerocopy", 5_000, 200_000, b_order.len(), || {
        decode_from_slice::<OrderBorrowed>(black_box(&b_order)).unwrap().items.len()
    });
}

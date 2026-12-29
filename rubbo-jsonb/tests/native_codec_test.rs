use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use rubbo_jsonb::constants::*;
use rubbo_jsonb::{
    decode_from_slice, decode_from_slice_with_max_depth, encode_to_vec, encode_to_vec_into,
    from_slice, to_vec, Error, JsonbDecode, JsonbEncode,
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
#[serde(rename_all = "camelCase")]
struct GoldenItem {
    sku: String,
    qty: i32,
    price: String,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, JsonbEncode, JsonbDecode)]
#[serde(rename_all = "camelCase")]
struct GoldenOrder {
    order_no: String,
    buyer: User,
    items: Vec<GoldenItem>,
    total: String,
    trace_id: String,
    order_date: String,
    order_time: String,
    created_at: String,
    zoned_at: String,
    legacy_date: i64,
    instant: i64,
}

#[test]
fn test_native_decodes_fastjson2_golden_list_with_symbols_and_typed_any() {
    // Real Alibaba FastJson2 2.0.66 output with WriteClassName + WriteNameAsSymbol + alphabetical order
    let bytes: &[u8] = &[
        0x92, 0x63, 0x6a, 0x61, 0x76, 0x61, 0x2e, 0x75, 0x74, 0x69, 0x6c, 0x2e, 0x41, 0x72, 0x72,
        0x61, 0x79, 0x73, 0x24, 0x41, 0x72, 0x72, 0x61, 0x79, 0x4c, 0x69, 0x73, 0x74, 0x00, 0x97,
        0x92, 0x58, 0x47, 0x65, 0x6e, 0x56, 0x65, 0x63, 0x74, 0x6f, 0x72, 0x73, 0x24, 0x55, 0x73,
        0x65, 0x72, 0x01, 0xa6, 0x7f, 0x4f, 0x61, 0x63, 0x74, 0x69, 0x76, 0x65, 0x02, 0xb1, 0x7f,
        0x4c, 0x61, 0x67, 0x65, 0x03, 0xbd, 0x1c, 0x7f, 0x50, 0x62, 0x61, 0x6c, 0x61, 0x6e, 0x63,
        0x65, 0x04, 0xb4, 0xd0, 0x64, 0x7f, 0x4e, 0x67, 0x72, 0x61, 0x64, 0x65, 0x05, 0x90, 0x38,
        0x41, 0x7f, 0x4b, 0x69, 0x64, 0x06, 0xe1, 0x7f, 0x4d, 0x6e, 0x61, 0x6d, 0x65, 0x07, 0x7c,
        0x04, 0x20, 0x5f, 0x09, 0x4e, 0x7f, 0x4f, 0x72, 0x61, 0x74, 0x69, 0x6e, 0x67, 0x08, 0xb7,
        0x40, 0x90, 0x00, 0x00, 0x7f, 0x4e, 0x73, 0x63, 0x6f, 0x72, 0x65, 0x09, 0xbc, 0x03, 0xb6,
        0xa5, 0x92, 0x01, 0xa6, 0x7f, 0x02, 0xb0, 0x7f, 0x03, 0xbd, 0x23, 0x7f, 0x04, 0xb2, 0x7f,
        0x05, 0x90, 0x44, 0x4e, 0x2d, 0x7f, 0x06, 0xe2, 0x7f, 0x07, 0x7c, 0x04, 0x4e, 0x67, 0xdb,
        0x56, 0x7f, 0x08, 0xb6, 0x05, 0x7f, 0x09, 0xbc, 0x04, 0x00, 0xa5, 0x92, 0x01, 0xa6, 0x7f,
        0x02, 0xb1, 0x7f, 0x03, 0xbd, 0xfb, 0x7f, 0x04, 0xb3, 0x7f, 0x05, 0x90, 0x38, 0x42, 0x7f,
        0x06, 0xbe, 0x00, 0x00, 0x00, 0x00, 0xb2, 0xd0, 0x5e, 0x00, 0x7f, 0x07, 0x4d, 0x63, 0x61,
        0x66, 0xe9, 0x7f, 0x08, 0xb7, 0x40, 0x50, 0x00, 0x00, 0x7f, 0x09, 0xbc, 0xfe, 0xd4, 0xa5,
    ];

    let via_serde: Vec<User> = from_slice(bytes).unwrap();
    let via_native: Vec<User> = decode_from_slice(bytes).unwrap();
    assert_eq!(via_native, via_serde);

    // Re-encode with native and verify byte-for-byte identity with serde
    let ser_bytes = to_vec(&via_native).unwrap();
    let nat_bytes = encode_to_vec(&via_native).unwrap();
    assert_eq!(nat_bytes, ser_bytes);

    let mut into_buf = Vec::new();
    encode_to_vec_into(&via_native, &mut into_buf).unwrap();
    assert_eq!(into_buf, ser_bytes);
}

#[test]
fn test_native_decodes_fastjson2_golden_complex_nested_order() {
    let bytes: &[u8] = &[
        0x92, 0x59, 0x47, 0x65, 0x6e, 0x56, 0x65, 0x63, 0x74, 0x6f, 0x72, 0x73, 0x24, 0x4f, 0x72,
        0x64, 0x65, 0x72, 0x00, 0xa6, 0x7f, 0x4e, 0x62, 0x75, 0x79, 0x65, 0x72, 0x01, 0xa6, 0x7f,
        0x4f, 0x61, 0x63, 0x74, 0x69, 0x76, 0x65, 0x02, 0xb1, 0x7f, 0x4c, 0x61, 0x67, 0x65, 0x03,
        0xbd, 0x1c, 0x7f, 0x50, 0x62, 0x61, 0x6c, 0x61, 0x6e, 0x63, 0x65, 0x04, 0xb4, 0xd0, 0x64,
        0x7f, 0x4e, 0x67, 0x72, 0x61, 0x64, 0x65, 0x05, 0x90, 0x38, 0x41, 0x7f, 0x4b, 0x69, 0x64,
        0x06, 0xe1, 0x7f, 0x4d, 0x6e, 0x61, 0x6d, 0x65, 0x07, 0x7c, 0x04, 0x20, 0x5f, 0x09, 0x4e,
        0x7f, 0x4f, 0x72, 0x61, 0x74, 0x69, 0x6e, 0x67, 0x08, 0xb7, 0x40, 0x90, 0x00, 0x00, 0x7f,
        0x4e, 0x73, 0x63, 0x6f, 0x72, 0x65, 0x09, 0xbc, 0x03, 0xb6, 0xa5, 0x7f, 0x52, 0x63, 0x72,
        0x65, 0x61, 0x74, 0x65, 0x64, 0x41, 0x74, 0x0a, 0xa8, 0x07, 0xea, 0x0c, 0x1d, 0x09, 0x05,
        0x03, 0x00, 0x7f, 0x50, 0x69, 0x6e, 0x73, 0x74, 0x61, 0x6e, 0x74, 0x0b, 0xae, 0xbf, 0x65,
        0x53, 0xf1, 0x00, 0x48, 0x07, 0x54, 0xd4, 0xc0, 0x7f, 0x4e, 0x69, 0x74, 0x65, 0x6d, 0x73,
        0x0c, 0x92, 0x63, 0x6a, 0x61, 0x76, 0x61, 0x2e, 0x75, 0x74, 0x69, 0x6c, 0x2e, 0x41, 0x72,
        0x72, 0x61, 0x79, 0x73, 0x24, 0x41, 0x72, 0x72, 0x61, 0x79, 0x4c, 0x69, 0x73, 0x74, 0x0d,
        0x96, 0xa6, 0x7f, 0x4e, 0x70, 0x72, 0x69, 0x63, 0x65, 0x0e, 0xb9, 0x02, 0x3f, 0xcf, 0x7f,
        0x4c, 0x71, 0x74, 0x79, 0x0f, 0x02, 0x7f, 0x4c, 0x73, 0x6b, 0x75, 0x10, 0x4f, 0x53, 0x4b,
        0x55, 0x2d, 0x30, 0x31, 0xa5, 0xa6, 0x7f, 0x0e, 0xb8, 0xd0, 0x64, 0x7f, 0x0f, 0x01, 0x7f,
        0x10, 0x7c, 0x12, 0x53, 0x00, 0x4b, 0x00, 0x55, 0x00, 0x2d, 0x00, 0x30, 0x00, 0x32, 0x00,
        0x2d, 0x00, 0x2d, 0x4e, 0x87, 0x65, 0xa5, 0x7f, 0x53, 0x6c, 0x65, 0x67, 0x61, 0x63, 0x79,
        0x44, 0x61, 0x74, 0x65, 0x11, 0xab, 0x00, 0x00, 0x01, 0x8b, 0xcf, 0xe5, 0x68, 0x7b, 0x7f,
        0x52, 0x6f, 0x72, 0x64, 0x65, 0x72, 0x44, 0x61, 0x74, 0x65, 0x12, 0xa9, 0x07, 0xea, 0x0c,
        0x1d, 0x7f, 0x50, 0x6f, 0x72, 0x64, 0x65, 0x72, 0x4e, 0x6f, 0x13, 0x7c, 0x16, 0x4f, 0x00,
        0x52, 0x00, 0x44, 0x00, 0x2d, 0x00, 0x32, 0x00, 0x30, 0x00, 0x32, 0x00, 0x36, 0x00, 0x2d,
        0x00, 0x2d, 0x4e, 0x87, 0x65, 0x7f, 0x52, 0x6f, 0x72, 0x64, 0x65, 0x72, 0x54, 0x69, 0x6d,
        0x65, 0x14, 0xa7, 0x09, 0x05, 0x03, 0x00, 0x7f, 0x4e, 0x74, 0x6f, 0x74, 0x61, 0x6c, 0x15,
        0xb9, 0x02, 0x44, 0x36, 0xae, 0x7f, 0x50, 0x74, 0x72, 0x61, 0x63, 0x65, 0x49, 0x64, 0x16,
        0xbb, 0x0b, 0x52, 0xb7, 0xd2, 0xdc, 0xc8, 0x0c, 0xd2, 0xe3, 0xff, 0xff, 0xff, 0x7f, 0x50,
        0x7a, 0x6f, 0x6e, 0x65, 0x64, 0x41, 0x74, 0x17, 0xaa, 0x07, 0xea, 0x0c, 0x1d, 0x09, 0x05,
        0x03, 0x00, 0x56, 0x41, 0x73, 0x69, 0x61, 0x2f, 0x53, 0x68, 0x61, 0x6e, 0x67, 0x68, 0x61,
        0x69, 0xa5,
    ];

    let via_serde: GoldenOrder = from_slice(bytes).unwrap();
    let via_native: GoldenOrder = decode_from_slice(bytes).unwrap();
    assert_eq!(via_native, via_serde);
}

#[test]
fn test_native_edge_structs_and_attributes() {
    #[derive(Debug, PartialEq, Serialize, Deserialize, JsonbEncode, JsonbDecode)]
    struct Empty {}

    #[derive(Debug, PartialEq, Serialize, Deserialize, JsonbEncode, JsonbDecode)]
    struct Single {
        a: i32,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize, JsonbEncode, JsonbDecode)]
    struct UnitStruct;

    #[derive(Debug, PartialEq, Serialize, Deserialize, JsonbEncode, JsonbDecode)]
    struct Newtype(i64);

    #[derive(Debug, PartialEq, Serialize, Deserialize, JsonbEncode, JsonbDecode)]
    struct TupleStruct(String, i32, bool);

    #[derive(Debug, PartialEq, Serialize, Deserialize, JsonbEncode, JsonbDecode)]
    struct GenericWrap<T> {
        #[serde(rename = "very_long_field_name_exceeding_sixteen_bytes_1234567890")]
        long_key: T,
        #[serde(rename = "中文键")]
        zh_key: i32,
        #[serde(default)]
        opt_default: i32,
        opt_val: Option<String>,
        #[serde(skip)]
        skipped: usize,
    }

    let e = Empty {};
    let eb = encode_to_vec(&e).unwrap();
    assert_eq!(eb, to_vec(&e).unwrap());
    assert_eq!(decode_from_slice::<Empty>(&eb).unwrap(), e);

    let s = Single { a: 7 };
    let sb = encode_to_vec(&s).unwrap();
    assert_eq!(sb, to_vec(&s).unwrap());
    assert_eq!(decode_from_slice::<Single>(&sb).unwrap(), s);
    // Truncated single struct must return Eof, not panic or OOB
    assert!(matches!(decode_from_slice::<Single>(&sb[..3]), Err(Error::Eof)));

    let u = UnitStruct;
    let ub = encode_to_vec(&u).unwrap();
    assert_eq!(ub, to_vec(&u).unwrap());
    assert_eq!(decode_from_slice::<UnitStruct>(&ub).unwrap(), u);

    let nt = Newtype(123_456_789_012);
    let ntb = encode_to_vec(&nt).unwrap();
    assert_eq!(ntb, to_vec(&nt).unwrap());
    assert_eq!(decode_from_slice::<Newtype>(&ntb).unwrap(), nt);

    let ts = TupleStruct("hello".to_string(), -42, true);
    let tsb = encode_to_vec(&ts).unwrap();
    assert_eq!(tsb, to_vec(&ts).unwrap());
    assert_eq!(decode_from_slice::<TupleStruct>(&tsb).unwrap(), ts);

    let gw = GenericWrap {
        long_key: "value".to_string(),
        zh_key: 99,
        opt_default: 42,
        opt_val: Some("ok".to_string()),
        skipped: 0,
    };
    let gwb = encode_to_vec(&gw).unwrap();
    assert_eq!(gwb, to_vec(&gw).unwrap());
    assert_eq!(decode_from_slice::<GenericWrap<String>>(&gwb).unwrap(), gw);

    // Out-of-order + missing default/Option + extra unknown complex fields
    let mut raw_map: HashMap<String, serde_json::Value> = HashMap::new();
    raw_map.insert("中文键".to_string(), serde_json::json!(777));
    raw_map.insert(
        "very_long_field_name_exceeding_sixteen_bytes_1234567890".to_string(),
        serde_json::json!("reordered"),
    );
    raw_map.insert("unknown_nested".to_string(), serde_json::json!({"x": [1, 2, "abc", true, null, 2.5]}));
    let map_bytes = to_vec(&raw_map).unwrap();
    let decoded: GenericWrap<String> = decode_from_slice(&map_bytes).unwrap();
    assert_eq!(
        decoded,
        GenericWrap {
            long_key: "reordered".to_string(),
            zh_key: 777,
            opt_default: 0,
            opt_val: None,
            skipped: 0,
        }
    );
}

#[test]
fn test_native_recursive_depth_limit() {
    #[derive(Debug, PartialEq, JsonbEncode, JsonbDecode)]
    struct Node {
        v: i32,
        next: Option<Box<Node>>,
    }

    let mut node = Node { v: 0, next: None };
    for i in 1..=20 {
        node = Node {
            v: i,
            next: Some(Box::new(node)),
        };
    }
    let bytes = encode_to_vec(&node).unwrap();
    assert_eq!(decode_from_slice::<Node>(&bytes).unwrap(), node);

    // Lower max_depth must reject cleanly without stack overflow
    let err = decode_from_slice_with_max_depth::<Node>(&bytes, 10);
    assert!(matches!(err, Err(Error::DepthLimitExceeded(10))));
}

#[test]
fn test_native_maps_and_cow_and_borrowed() {
    let mut hm = HashMap::new();
    hm.insert("k1".to_string(), 10i32);
    hm.insert("中文".to_string(), -20i32);
    let hmb = encode_to_vec(&hm).unwrap();
    assert_eq!(decode_from_slice::<HashMap<String, i32>>(&hmb).unwrap(), hm);

    let mut bm = BTreeMap::new();
    bm.insert("a".to_string(), "hello".to_string());
    bm.insert("b".to_string(), "世界🌍".to_string());
    let bmb = encode_to_vec(&bm).unwrap();
    assert_eq!(bmb, to_vec(&bm).unwrap());
    assert_eq!(decode_from_slice::<BTreeMap<String, String>>(&bmb).unwrap(), bm);

    let cow_ascii: Cow<'_, str> = Cow::Borrowed("pure_ascii_1234567890");
    let cb = encode_to_vec(&cow_ascii).unwrap();
    let decoded_cow: Cow<'_, str> = decode_from_slice(&cb).unwrap();
    assert!(matches!(decoded_cow, Cow::Borrowed("pure_ascii_1234567890")));

    let u = User {
        id: -987_654_321_012,
        name: "alice_smith".to_string(),
        age: -5,
        score: -1024,
        grade: '🦀',
        active: false,
        balance: 0.0,
        rating: 12.0,
    };
    let ub = encode_to_vec(&u).unwrap();
    assert_eq!(ub, to_vec(&u).unwrap());
    let ub_dec: UserBorrowed<'_> = decode_from_slice(&ub).unwrap();
    assert_eq!(ub_dec.id, u.id);
    assert_eq!(ub_dec.name, "alice_smith");
    assert_eq!(ub_dec.grade, '🦀');
    assert_eq!(ub_dec.balance, 0.0);
    assert_eq!(ub_dec.rating, 12.0);
}

#[test]
fn test_exhaustive_ascii_and_utf8_boundaries() {
    // Test every string length 0..=80 with pure ASCII and with a non-ASCII char at every position
    for len in 0..=80usize {
        let ascii: String = (0..len).map(|i| (b'a' + (i % 26) as u8) as char).collect();
        let b_ser = to_vec(&ascii).unwrap();
        let b_nat = encode_to_vec(&ascii).unwrap();
        assert_eq!(b_ser, b_nat, "mismatch for ascii len {}", len);
        assert_eq!(from_slice::<String>(&b_ser).unwrap(), ascii);
        assert_eq!(decode_from_slice::<String>(&b_nat).unwrap(), ascii);
        assert_eq!(from_slice::<&str>(&b_ser).unwrap(), ascii.as_str());
        assert_eq!(decode_from_slice::<&str>(&b_nat).unwrap(), ascii.as_str());

        // Place a 3-byte CJK char at beginning, middle, and end (keeping total bytes varied)
        for pos in [0, len / 2, len] {
            let mut s = String::new();
            s.push_str(&ascii[..pos]);
            s.push('中');
            s.push_str(&ascii[pos..]);
            let bs = to_vec(&s).unwrap();
            let bn = encode_to_vec(&s).unwrap();
            assert_eq!(bs, bn, "mismatch for utf8 len {} pos {}", len, pos);
            assert_eq!(from_slice::<String>(&bs).unwrap(), s);
            assert_eq!(decode_from_slice::<String>(&bn).unwrap(), s);
            assert_eq!(from_slice::<&str>(&bs).unwrap(), s.as_str());
            assert_eq!(decode_from_slice::<&str>(&bn).unwrap(), s.as_str());
        }
    }

    // Pure CJK strings of 1..=20 characters (exercises 2x-unrolled 6-byte CJK validator + tail)
    for n in 1..=20 {
        let zh = "阿里巴巴高性能序列化框架测试数据中文字符".chars().cycle().take(n).collect::<String>();
        let bs = to_vec(&zh).unwrap();
        let bn = encode_to_vec(&zh).unwrap();
        assert_eq!(bs, bn);
        assert_eq!(from_slice::<String>(&bs).unwrap(), zh);
        assert_eq!(decode_from_slice::<String>(&bn).unwrap(), zh);
    }

    // Invalid UTF-8 sequences inside BC_STR_UTF8 MUST be rejected by BOTH serde and native
    let invalid_utf8_cases: &[&[u8]] = &[
        &[0x80],                                           // lone continuation
        &[0xC0, 0x80],                                     // overlong 2-byte NUL
        &[0xC1, 0xBF],                                     // overlong 2-byte
        &[0xC2],                                           // truncated 2-byte
        &[0xE0, 0x9F, 0x80],                               // overlong 3-byte
        &[0xE4, 0xB8],                                     // truncated 3-byte
        &[0xE4, 0x00, 0xAD],                               // bad continuation byte 1
        &[0xE4, 0xB8, 0xC0],                               // bad continuation byte 2
        &[0xED, 0xA0, 0x80],                               // UTF-16 high surrogate U+D800
        &[0xED, 0xBF, 0xBF],                               // UTF-16 low surrogate U+DFFF
        &[0xF0, 0x8F, 0xBF, 0xBF],                         // overlong 4-byte
        &[0xF4, 0x90, 0x80, 0x80],                         // > U+10FFFF
        // Valid 2x CJK prefix (6 bytes) followed by invalid surrogate
        &[0xE4, 0xB8, 0xAD, 0xE6, 0x96, 0x87, 0xED, 0xA0, 0x80],
        // Valid 2x CJK prefix + bad continuation at byte 5
        &[0xE4, 0xB8, 0xAD, 0xE6, 0x96, 0x7F, 0xE4, 0xB8, 0xAD],
    ];
    for &bad in invalid_utf8_cases {
        let mut payload = vec![BC_STR_UTF8, bad.len() as u8];
        payload.extend_from_slice(bad);
        assert!(
            matches!(from_slice::<String>(&payload), Err(Error::Syntax)),
            "serde accepted invalid utf8: {:02x?}",
            bad
        );
        assert!(
            matches!(decode_from_slice::<String>(&payload), Err(Error::Syntax)),
            "native accepted invalid utf8: {:02x?}",
            bad
        );
    }

    // Valid tricky UTF-8 edge cases (U+0080, U+07FF, U+0800, U+D7FF, U+E000, U+FFFF, U+10000, U+10FFFF)
    let valid_tricky = "\u{0080}\u{07FF}\u{0800}\u{D7FF}\u{E000}\u{FFFF}\u{10000}\u{10FFFF}中文🦀";
    let bs = to_vec(&valid_tricky).unwrap();
    let bn = encode_to_vec(&valid_tricky).unwrap();
    assert_eq!(bs, bn);
    assert_eq!(from_slice::<String>(&bs).unwrap(), valid_tricky);
    assert_eq!(decode_from_slice::<String>(&bn).unwrap(), valid_tricky);
}

#[test]
fn test_native_u64_overflow_rejected() {
    assert!(matches!(
        encode_to_vec(&u64::MAX),
        Err(Error::UnsupportedType(_))
    ));
}

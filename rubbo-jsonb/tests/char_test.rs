use rubbo_jsonb::{to_vec, from_slice};
use rubbo_jsonb::constants::BC_CHAR;

#[test]
fn test_char_simple() {
    // FastJson2 encodes BC_CHAR as: 0x90 + writeInt32(ch)
    // 'a' = 97 -> 2-byte compact int32: 0x38 0x61
    let c = 'a';
    let bytes = to_vec(&c).unwrap();
    assert_eq!(bytes, vec![BC_CHAR, 0x38, 0x61]);

    let c2: char = from_slice(&bytes).unwrap();
    assert_eq!(c, c2);
}

#[test]
fn test_char_small_control_ascii() {
    // '\n' = 10 -> 1-byte compact int32: 0x0a
    let c = '\n';
    let bytes = to_vec(&c).unwrap();
    assert_eq!(bytes, vec![BC_CHAR, 0x0a]);

    let c2: char = from_slice(&bytes).unwrap();
    assert_eq!(c, c2);
}

#[test]
fn test_char_extended_ascii() {
    // 'ÿ' = 255 -> 2-byte compact int32: 0x38 0xff
    let c = 'ÿ';
    let bytes = to_vec(&c).unwrap();
    assert_eq!(bytes, vec![BC_CHAR, 0x38, 0xff]);

    let c2: char = from_slice(&bytes).unwrap();
    assert_eq!(c, c2);
}

#[test]
fn test_char_wide() {
    // '你' = 0x4f60 (20320) -> 3-byte compact int32: 0x44 0x4f 0x60
    let c = '你';
    let bytes = to_vec(&c).unwrap();
    assert_eq!(bytes, vec![BC_CHAR, 0x44, 0x4f, 0x60]);

    let c2: char = from_slice(&bytes).unwrap();
    assert_eq!(c, c2);
}

#[test]
fn test_char_emoji() {
    // '🦀' = 0x1F980 (129408) -> 3-byte compact int32
    let c = '🦀';
    let bytes = to_vec(&c).unwrap();
    assert_eq!(bytes[0], BC_CHAR);

    let c2: char = from_slice(&bytes).unwrap();
    assert_eq!(c, c2);
}

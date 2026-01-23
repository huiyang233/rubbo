use rubbo_jsonb::{to_vec, from_slice};

#[test]
fn test_char_simple() {
    let c = 'a';
    let bytes = to_vec(&c).unwrap();
    // 0x90 = BC_CHAR
    assert_eq!(bytes[0], 0x90);
    assert_eq!(bytes[1], b'a');
    
    let c2: char = from_slice(&bytes).unwrap();
    assert_eq!(c, c2);
}

#[test]
fn test_char_extended_ascii() {
    let c = 'ÿ'; // 0xFF
    let bytes = to_vec(&c).unwrap();
    assert_eq!(bytes[0], 0x90);
    assert_eq!(bytes[1], 0xFF);
    
    let c2: char = from_slice(&bytes).unwrap();
    assert_eq!(c, c2);
}

#[test]
fn test_char_wide() {
    let c = '你'; // Beyond 0xFF
    let bytes = to_vec(&c).unwrap();
    // Should fallback to String serialization
    // Not 0x90
    assert_ne!(bytes[0], 0x90);
    
    let c2: char = from_slice(&bytes).unwrap();
    assert_eq!(c, c2);
}

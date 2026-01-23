
use rubbo_jsonb::{to_vec, from_slice};
// use serde::{Serialize, Deserialize};

#[test]
fn test_tuple_serialization() {
    let args = ("rubbo",);
    let bytes = to_vec(&args).unwrap();
    
    // Expected:
    // Array Fix 1 (0x95) -> 0x94 + 1 = 0x95
    // String "rubbo" -> 0x49 + 5 = 0x4e (0x49 is min fix str, 0x4e is len 5?)
    // Wait, constants.rs: BC_STR_ASCII_FIX_MIN = 0x49.
    // 0x49 + 5 = 0x4E.
    // "rubbo" bytes: 72 75 62 62 6f
    
    println!("Bytes: {:?}", bytes);
    assert_eq!(bytes[0], 0x95); // Array len 1
    assert_eq!(bytes[1], 0x4e); // String len 5
    assert_eq!(&bytes[2..], b"rubbo");
}

#[test]
fn test_tuple_deserialization() {
    let data = vec![0x95, 0x4e, 0x72, 0x75, 0x62, 0x62, 0x6f];
    let args: (String,) = from_slice(&data).unwrap();
    assert_eq!(args.0, "rubbo");
}

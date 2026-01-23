
use rubbo_jsonb::to_vec;
// use serde::Serialize;

#[test]
fn test_string_serialization() {
    let arg = "rubbo";
    let bytes = to_vec(&arg).unwrap();
    
    // Expected:
    // String "rubbo" -> 0x49 + 5 = 0x4e
    // "rubbo" bytes: 72 75 62 62 6f
    
    println!("Bytes: {:?}", bytes);
    assert_eq!(bytes.len(), 6);
    assert_eq!(bytes[0], 0x4e); // String len 5
    assert_eq!(&bytes[1..], b"rubbo");
}

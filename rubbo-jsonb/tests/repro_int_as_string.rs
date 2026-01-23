
use rubbo_jsonb::de::from_slice;
use serde::Deserialize;
use rubbo_jsonb::constants::*;

#[derive(Debug, Deserialize, PartialEq)]
struct HelloArgs {
    name: String,
    id: i32,
}

#[test]
fn test_repro_typed_any_with_int_as_string() {
    // Reproduction based on user logs
    // 92 5e ... (com.example.HelloArgs)
    // 00 (skipped ID)
    // a6 (BC_OBJECT)
    // 7f (skipped marker)
    // 4d 6e 61 6d 65 ("name")
    // 01 (int 1, expected String)
    // ...
    
    let mut data = Vec::new();
    data.push(BC_TYPED_ANY);
    
    let type_name = "com.example.HelloArgs";
    data.push(0x49 + type_name.len() as u8);
    data.extend_from_slice(type_name.as_bytes());
    
    data.push(0x00); // Object ID 0
    data.push(BC_OBJECT); // 0xa6
    
    data.push(0x7f); // Unknown marker
    
    let key1 = "name";
    data.push(0x49 + key1.len() as u8);
    data.extend_from_slice(key1.as_bytes());
    
    // Value: 0x01 (Integer 1).
    // Followed by string "f:..."
    // Fix should SKIP 0x01 and read "f:..."
    data.push(0x01);
    
    // String value "f:..."
    let val_f = "f:some_value";
    data.push(0x49 + val_f.len() as u8);
    data.extend_from_slice(val_f.as_bytes());
    
    let key2 = "id";
    data.push(0x49 + key2.len() as u8);
    data.extend_from_slice(key2.as_bytes());
    
    data.push(0x48); // BC_INT32
    data.extend_from_slice(&123i32.to_be_bytes());
    
    data.push(0xa5); // BC_OBJECT_END
    
    println!("Testing Repro TypedAny with Int as String");
    let result: HelloArgs = from_slice(&data).unwrap();
    println!("Parsed Result: {:?}", result);
    
    // Verify name is "f:some_value"
    assert_eq!(result.name, "f:some_value");
    assert_eq!(result.id, 123);
}

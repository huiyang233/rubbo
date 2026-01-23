
use rubbo_jsonb::de::from_slice;
use serde::Deserialize;
use rubbo_jsonb::constants::*;

#[derive(Debug, Deserialize, PartialEq)]
struct HelloArgs {
    name: String,
    age: Option<i32>,
}

#[test]
fn test_repro_int_field_with_marker() {
    // Reproduction for age field with integer marker
    // ...
    // 7f "age" 01 0a (10)
    // 7f "name" 02 "f:..."
    
    let mut data = Vec::new();
    data.push(BC_TYPED_ANY);
    
    let type_name = "com.example.HelloArgs";
    data.push(0x49 + type_name.len() as u8);
    data.extend_from_slice(type_name.as_bytes());
    
    data.push(0x00); // Object ID
    data.push(BC_OBJECT);
    
    // Field 1: age
    data.push(0x7f);
    let key_age = "age";
    data.push(0x49 + key_age.len() as u8);
    data.extend_from_slice(key_age.as_bytes());
    
    // Marker 01
    data.push(0x01);
    // Value 10 (0x0a)
    data.push(0x0a);
    
    // Field 2: name
    data.push(0x7f);
    let key_name = "name";
    data.push(0x49 + key_name.len() as u8);
    data.extend_from_slice(key_name.as_bytes());
    
    // Marker 02
    data.push(0x02);
    // Value "f:val"
    let val_name = "f:val";
    data.push(0x49 + val_name.len() as u8);
    data.extend_from_slice(val_name.as_bytes());
    
    data.push(BC_OBJECT_END);
    
    println!("Testing Repro Int Field with Marker");
    let result: HelloArgs = from_slice(&data).unwrap();
    println!("Parsed: {:?}", result);
    
    assert_eq!(result.age, Some(10));
    assert_eq!(result.name, "f:val");
}

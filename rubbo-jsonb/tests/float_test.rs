use rubbo_jsonb::{to_vec, from_slice};

#[test]
fn test_f32() {
    let v: f32 = 1.2345;
    let bytes = to_vec(&v).unwrap();
    // 0xb7 = BC_FLOAT
    assert_eq!(bytes[0], 0xb7); 
    let v2: f32 = from_slice(&bytes).unwrap();
    assert_eq!(v, v2);
}

#[test]
fn test_f64() {
    let v: f64 = 123.456;
    let bytes = to_vec(&v).unwrap();
    // 0xb5 = BC_DOUBLE
    assert_eq!(bytes[0], 0xb5);
    let v2: f64 = from_slice(&bytes).unwrap();
    assert_eq!(v, v2);
}

#[test]
fn test_f64_negative() {
    let v: f64 = -999.99;
    let bytes = to_vec(&v).unwrap();
    let v2: f64 = from_slice(&bytes).unwrap();
    assert_eq!(v, v2);
}

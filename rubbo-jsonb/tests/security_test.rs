use rubbo_jsonb::{from_slice, to_vec, Error};
use rubbo_jsonb::constants::{BC_BINARY, BC_OBJECT, BC_REFERENCE, BC_STR_UTF8, BC_TYPED_ANY};
use serde::de::IgnoredAny;

#[test]
fn test_depth_limit_prevents_stack_overflow_on_markers() {
    // 500 consecutive 0x7f (BC_SYMBOL) bytes must be rejected immediately without stack overflow
    let payload = vec![0x7f_u8; 500];
    let res: Result<IgnoredAny, Error> = from_slice(&payload);
    assert!(matches!(res, Err(Error::Syntax) | Err(Error::DepthLimitExceeded(_))), "got: {:?}", res);
}

#[test]
fn test_depth_limit_prevents_stack_overflow_on_typed_any() {
    let mut payload = Vec::new();
    for _ in 0..300 {
        payload.push(BC_TYPED_ANY);
        payload.push(0x49); // empty fixed ascii string
    }
    payload.push(0x00);
    let res: Result<IgnoredAny, Error> = from_slice(&payload);
    assert!(matches!(res, Err(Error::DepthLimitExceeded(_))), "got: {:?}", res);
}

#[test]
fn test_depth_limit_prevents_stack_overflow_on_nested_objects() {
    let payload = vec![BC_OBJECT; 300];
    let res: Result<IgnoredAny, Error> = from_slice(&payload);
    assert!(res.is_err());
}

#[test]
fn test_depth_limit_prevents_stack_overflow_on_reference_chain() {
    let mut payload = vec![BC_TYPED_ANY];
    payload.extend(std::iter::repeat_n(BC_REFERENCE, 300));
    let res: Result<IgnoredAny, Error> = from_slice(&payload);
    assert!(res.is_err());
}

#[test]
fn test_negative_length_rejected_without_panic() {
    // BC_STR_UTF8 followed by -1 (0xff in compact i32)
    let payload = vec![BC_STR_UTF8, 0xff, b'a', b'b'];
    let res: Result<String, Error> = from_slice(&payload);
    assert!(matches!(res, Err(Error::InvalidLength(-1))), "got: {:?}", res);

    // BC_BINARY followed by -16 (0xf0 in compact i32)
    let payload_bin = vec![BC_BINARY, 0xf0, 1, 2, 3];
    let res_bin: Result<Vec<u8>, Error> = from_slice(&payload_bin);
    assert!(matches!(res_bin, Err(Error::InvalidLength(-16))), "got: {:?}", res_bin);
}

#[test]
fn test_u64_overflow_rejected_instead_of_corrupting() {
    let res = to_vec(&u64::MAX);
    assert!(matches!(res, Err(Error::UnsupportedType(_))));
}

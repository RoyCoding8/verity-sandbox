use verity_core::json::{parse_json, to_json_string, JsonValue};

#[test]
fn serializer_emits_exact_json_for_representative_values() {
    for (value, expected) in [
        (
            JsonValue::String("\"\\\n\r\t\u{001f}é".into()),
            r#""\"\\\n\r\t\u001fé""#,
        ),
        (JsonValue::Number(-0.0), "0"),
        (JsonValue::Number(12.5), "12.5"),
        (
            JsonValue::Array(vec![JsonValue::Bool(true), JsonValue::Null]),
            "[true,null]",
        ),
    ] {
        let serialized = to_json_string(&value);
        assert_eq!(serialized, expected);
        assert_eq!(parse_json(&serialized).unwrap(), value);
    }
    assert_eq!(to_json_string(&JsonValue::Number(f64::INFINITY)), "null");
}

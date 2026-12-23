//! Shared by the binary tests of both transports.

/// The RUSTSEC-2026-0650 payload: arrays hidden in the string of serde_json's private `RawValue`
/// key, layer in layer. serde_json before 1.0.157 overflowed the stack parsing it, past its own
/// nesting limit of 128.
pub fn nested_raw_value(layers: usize) -> String {
    let (open, close) = ("[".repeat(120), "]".repeat(120));
    (0..layers).fold("1".to_owned(), |inner, _| {
        let text = format!("{open}{inner}{close}")
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#)
    })
}

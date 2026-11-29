use super::normalize_list_id;

#[test]
fn list_id_gate_accepts_generated_shape_and_rejects_key_probes() {
    assert_eq!(
        normalize_list_id("list_0123456789abcdef0123456789abcdef").as_deref(),
        Some("list_0123456789abcdef0123456789abcdef")
    );
    // Store keys are `list:{id}` — separators or prefixes would probe or
    // collide onto another key namespace.
    for hostile in [
        "",
        "   ",
        "null",
        "list:other",
        "list_item:x:y",
        "../escape",
        &"a".repeat(65),
    ] {
        assert_eq!(normalize_list_id(hostile), None, "input: {hostile:?}");
    }
}

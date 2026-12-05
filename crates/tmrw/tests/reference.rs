//! The reference in `docs/reference/` is what `tmrw docs reference` renders from the code: a
//! command, a setting or a hook event that changes fails here until the pages are written again.

#[test]
fn the_committed_reference_matches_the_code() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/reference");
    let stale: Vec<&str> = tmrw::reference::pages()
        .iter()
        .filter(|(name, page)| std::fs::read_to_string(dir.join(name)).ok().as_ref() != Some(page))
        .map(|(name, _)| *name)
        .collect();
    assert!(
        stale.is_empty(),
        "docs/reference/{{{}}} differ from the code: run `tmrw docs reference` and commit",
        stale.join(",")
    );
}

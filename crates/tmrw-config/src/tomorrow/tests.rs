use serde_json::json;

use super::*;

fn senior_mode() -> Value {
    json!({
        "version": 1,
        "method": { "frame": "frame", "deliver": "tdd", "verify": "verify", "review": "review" },
        "proofs": ["senior-mode check"],
        "boundary": { "sizes": ["L"], "commands": ["senior-mode protected {base}"] }
    })
}

fn read(block: &Value, warnings: &mut Vec<String>) -> Option<PluginFields> {
    let skills = [
        "senior-mode:frame",
        "senior-mode:tdd",
        "senior-mode:verify",
        "senior-mode:review",
    ];
    PluginFields::read(
        Some(block),
        "senior-mode",
        |skill| skills.contains(&skill),
        warnings,
    )
}

#[test]
fn the_example_of_spec_3_reads_whole_and_quietly() {
    let mut warnings = Vec::new();
    let fields = read(&senior_mode(), &mut warnings).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    let method = fields.method().unwrap();
    assert_eq!(method.skill(Phase::Frame), Some("senior-mode:frame"));
    assert_eq!(method.skill(Phase::Deliver), Some("senior-mode:tdd"));
    assert_eq!(fields.proofs(), Some(&["senior-mode check".to_owned()][..]));
    let boundary = fields.boundary().unwrap();
    assert_eq!(boundary.sizes(), [Size::L]);
    assert_eq!(boundary.commands(), ["senior-mode protected {base}"]);
}

#[test]
fn an_unknown_version_or_none_sets_the_block_aside_with_a_warning() {
    let mut warnings = Vec::new();
    assert!(read(&json!({ "version": 2, "proofs": ["x"] }), &mut warnings).is_none());
    assert!(read(&json!({ "proofs": ["x"] }), &mut warnings).is_none());
    assert_eq!(warnings.len(), 2);
}

#[test]
fn unknown_fields_and_missing_skills_warn_and_the_rest_stays() {
    let mut warnings = Vec::new();
    let block = json!({ "version": 1, "extra": true, "method": { "deliver": "nope", "frame": "senior-mode:frame" } });
    let fields = read(&block, &mut warnings).unwrap();
    let method = fields.method().unwrap();
    assert_eq!(method.skill(Phase::Frame), Some("senior-mode:frame"));
    assert_eq!(method.skill(Phase::Deliver), None);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
}

#[test]
fn the_closest_method_wins_and_the_proofs_add_up() {
    let mut warnings = Vec::new();
    let first = read(&senior_mode(), &mut warnings).unwrap();
    let second = read(&senior_mode(), &mut warnings).unwrap();
    let methods = PluginMethods::new(
        vec![("near".into(), first), ("far".into(), second)],
        &mut warnings,
    );
    assert_eq!(methods.method().map(|(plugin, _)| plugin), Some("near"));
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("plugin near"));
    assert_eq!(
        methods.proofs().unwrap(),
        ["senior-mode check", "senior-mode check"]
    );
}

#[test]
fn an_agent_role_is_reviewer_or_security() {
    assert_eq!(
        AgentRole::of_block(&json!({ "role": "reviewer" })),
        Some(AgentRole::Reviewer)
    );
    assert_eq!(
        AgentRole::of_block(&json!({ "role": "security" })),
        Some(AgentRole::Security)
    );
    assert_eq!(AgentRole::of_block(&json!({ "role": "judge" })), None);
}

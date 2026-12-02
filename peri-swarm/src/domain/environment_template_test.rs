use serde_json::json;

use super::{
    NetworkAccess, OfficialEnvironmentTemplate, TemplateDefinition, TemplateDesktop,
    TemplateNetwork, TemplateNetworkView, TemplatePackages, TemplatePatch, TemplateRow,
    TemplateSkill,
};
use crate::domain::UpdateField;

#[test]
fn create_params_resolve_the_official_defaults() {
    let value = json!({
        "name": null,
        "capability_directories": null,
        "desktop": null,
        "network": null,
        "packages": null,
        "skills": null
    });
    let definition: TemplateDefinition =
        serde_json::from_value(value).expect("official template params");
    assert!(definition.name.is_none());
    assert!(definition.capability_directories.is_empty());
    assert!(definition.desktop.is_none());
    assert_eq!(definition.network.access, NetworkAccess::Enabled);
    assert!(definition.network.allowed_domains.is_empty());
    assert!(definition.network.blocked_domains.is_empty());
    let packages = TemplatePackages::default();
    assert_eq!(definition.packages, packages);
    assert!(definition.skills.is_empty());
}

#[test]
fn a_skill_reference_keeps_the_unresolved_version_selector() {
    let skill: TemplateSkill =
        serde_json::from_value(json!({"type": "skill_reference", "skill_id": "skill_1"}))
            .expect("skill reference");
    assert_eq!(
        skill,
        TemplateSkill::SkillReference {
            skill_id: "skill_1".into(),
            version: None
        }
    );
    let latest: TemplateSkill = serde_json::from_value(
        json!({"type": "skill_reference", "skill_id": "skill_1", "version": "latest"}),
    )
    .expect("latest");
    assert_eq!(
        latest,
        TemplateSkill::SkillReference {
            skill_id: "skill_1".into(),
            version: Some("latest".into())
        }
    );
}

#[test]
fn an_inline_skill_is_rejected_not_dropped() {
    let error = serde_json::from_value::<TemplateSkill>(json!({
        "type": "inline",
        "name": "skill",
        "description": "inline archive"
    }))
    .expect_err("inline skills are not storable");
    assert!(error.to_string().contains("inline"), "{error}");
}

#[test]
fn update_patches_replace_or_clear_the_whole_field() {
    let mut definition = TemplateDefinition {
        name: Some("old".into()),
        capability_directories: vec!["/opt".into()],
        desktop: Some(TemplateDesktop { enabled: true }),
        network: TemplateNetwork {
            access: NetworkAccess::Restricted,
            allowed_domains: vec!["example.test".into()],
            blocked_domains: vec!["blocked.test".into()],
        },
        packages: TemplatePackages {
            npm: vec!["left-pad".into()],
            ..TemplatePackages::default()
        },
        skills: vec![TemplateSkill::SkillReference {
            skill_id: "skill_1".into(),
            version: None,
        }],
    };
    let patch = TemplatePatch {
        name: UpdateField::Clear,
        capability_directories: UpdateField::Clear,
        desktop: UpdateField::Clear,
        network: UpdateField::Clear,
        packages: UpdateField::Clear,
        skills: UpdateField::Clear,
        updated_at: 5,
    };
    patch.apply_to(&mut definition);
    assert!(definition.name.is_none());
    assert!(definition.capability_directories.is_empty());
    assert!(definition.desktop.is_none());
    assert_eq!(definition.network, TemplateNetwork::default());
    assert_eq!(definition.packages, TemplatePackages::default());
    assert!(definition.skills.is_empty());
}

#[test]
fn an_omitted_update_field_keeps_the_stored_value() {
    let mut definition = TemplateDefinition {
        name: Some("kept".into()),
        network: TemplateNetwork {
            access: NetworkAccess::Disabled,
            allowed_domains: Vec::new(),
            blocked_domains: Vec::new(),
        },
        ..TemplateDefinition::default()
    };
    TemplatePatch::default().apply_to(&mut definition);
    assert_eq!(definition.name.as_deref(), Some("kept"));
    assert_eq!(definition.network.access, NetworkAccess::Disabled);
}

#[test]
fn the_projection_omits_blocked_domains_and_confidential_inputs() {
    let row = TemplateRow {
        id: "tmpl_0190d4a0-0000-7000-8000-000000000001".into(),
        created_at: 1,
        updated_at: 2,
        definition: TemplateDefinition {
            name: Some("node".into()),
            capability_directories: vec!["/opt".into()],
            network: TemplateNetwork {
                access: NetworkAccess::Restricted,
                allowed_domains: vec!["example.test".into()],
                blocked_domains: vec!["blocked.test".into()],
            },
            packages: TemplatePackages {
                npm: vec!["left-pad".into()],
                ..TemplatePackages::default()
            },
            skills: vec![TemplateSkill::SkillReference {
                skill_id: "skill_1".into(),
                version: Some("latest".into()),
            }],
            desktop: None,
        },
    };
    let value = serde_json::to_value(row.object()).expect("template json");
    assert_eq!(value["object"], "agent.environment.template");
    assert_eq!(value["network"]["access"], "restricted");
    assert_eq!(value["network"]["allowed_domains"], json!(["example.test"]));
    assert!(value["network"].get("blocked_domains").is_none());
    assert_eq!(value["files"], json!([]));
    assert_eq!(value["plugins"], json!([]));
    assert!(value.get("env").is_none());
    assert!(value.get("setup_commands").is_none());
    assert!(value.get("desktop").is_none());
    assert_eq!(value["skills"][0]["type"], "skill_reference");
    assert_eq!(value["skills"][0]["version"], "latest");
}

#[test]
fn a_desktop_is_projected_only_when_configured() {
    let row = TemplateRow {
        id: "tmpl_1".into(),
        created_at: 1,
        updated_at: 1,
        definition: TemplateDefinition {
            desktop: Some(TemplateDesktop { enabled: true }),
            ..TemplateDefinition::default()
        },
    };
    let value = serde_json::to_value(row.object()).expect("template json");
    assert_eq!(value["desktop"]["enabled"], true);
    let network = TemplateNetworkView::from(&TemplateNetwork::default());
    assert_eq!(network.access, NetworkAccess::Enabled);
    let empty = OfficialEnvironmentTemplate {
        id: "tmpl_2".into(),
        object: "agent.environment.template".into(),
        created_at: 1,
        updated_at: 1,
        name: None,
        capability_directories: Vec::new(),
        files: Vec::new(),
        network,
        packages: TemplatePackages::default(),
        plugins: Vec::new(),
        skills: Vec::new(),
        desktop: None,
    };
    let value = serde_json::to_value(empty).expect("template json");
    assert_eq!(value["capability_directories"], json!([]));
}

use super::*;
use crate::domain::template_bundle::{InlineSeedFile, TemplateBundle};
use crate::domain::{TemplateDefinition, TemplateRow};
use crate::store::postgres::test_fixture::TestSchema;
use crate::store::{SwarmStore, TemplateStore};

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn application_and_binding_commit_together_and_preserve_manifest_after_template_delete() {
    let fixture = TestSchema::create_required().await;
    let store = fixture.store().await;
    let template_id = "tmpl_application_fixture";
    store
        .create_template(TemplateRow::new(
            template_id.into(),
            1,
            1,
            TemplateDefinition::default(),
        ))
        .await
        .unwrap();
    let bundle = TemplateBundle::new(vec![InlineSeedFile::new(
        "/workspace/a.bin".into(),
        vec![0, 255],
    )
    .unwrap()])
    .unwrap();
    let id = "env_tpl_application_fixture";
    let binding = SwarmBindingRow {
        logical_env_id: id.into(),
        logical_id: String::new(),
        sandbox_id: "sbx_fixture".into(),
        workspace_path: "/fixture/workspace".into(),
        sandbox_root: "/fixture".into(),
        settings_profile: None,
        token_file: None,
        last_run_id: None,
        last_used_at: "2026-11-28T00:00:00Z".into(),
    };
    let snapshot = EnvironmentApplicationRow {
        logical_env_id: id.into(),
        environment_template_id: template_id.into(),
        seed_sha256: bundle.seed_sha256(),
        files: bundle.manifest(),
    };

    let pool = fixture.pool().await;
    // 注入仅在 application INSERT 生效的约束，验证首条 binding INSERT 同时回滚。
    sqlx::query("ALTER TABLE swarm_environment_applications ADD CONSTRAINT test_reject_application CHECK (FALSE)")
        .execute(&pool).await.unwrap();
    assert!(matches!(
        store.create_application(&binding, &snapshot).await,
        Err(ApplicationWriteError::NotCommitted)
    ));
    assert_eq!(store.swarm_get_binding(id).await.unwrap(), None);
    assert_eq!(store.get_application(id).await.unwrap(), None);
    sqlx::query(
        "ALTER TABLE swarm_environment_applications DROP CONSTRAINT test_reject_application",
    )
    .execute(&pool)
    .await
    .unwrap();

    store.create_application(&binding, &snapshot).await.unwrap();
    assert!(matches!(
        store.create_application(&binding, &snapshot).await,
        Err(ApplicationWriteError::NotCommitted)
    ));
    // 用 SQL 装入 v5 预留的 live 引用；D1 应用代码仍不能写它。
    sqlx::query("INSERT INTO swarm_automations (id, created_at, name, type, status, created_by, run_at, target_json, target_environment_template_id)
        VALUES ('auto_fk_fixture', 1, 'fixture', 'once', 'paused', '{\"type\":\"developer\"}', 1,
        jsonb_build_object('type', 'new_session', 'environment', jsonb_build_object('type', 'openai_hosted', 'environment_template_id', $1::text)), $1)")
        .bind(template_id).execute(&pool).await.unwrap();
    assert!(matches!(
        store.delete_template(template_id).await,
        Err(StoreError::InUse {
            resource: "automation",
            ..
        })
    ));
    sqlx::query("DELETE FROM swarm_automations WHERE id = 'auto_fk_fixture'")
        .execute(&pool)
        .await
        .unwrap();
    store.delete_template(template_id).await.unwrap();
    assert_eq!(store.get_application(id).await.unwrap(), Some(snapshot));
    assert_eq!(store.swarm_get_binding(id).await.unwrap(), Some(binding));
    assert!(store
        .swarm_delete_binding_if_unreferenced(id)
        .await
        .unwrap());
    assert_eq!(store.get_application(id).await.unwrap(), None);
    pool.close().await;
    store.close().await.unwrap();
    fixture.close().await;
}

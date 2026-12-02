use std::sync::Mutex;

use super::*;
use crate::domain::template_bundle::InlineSeedFile;
use crate::store::MemorySwarmStore;

#[derive(Default)]
struct Object(Mutex<Option<(String, Vec<u8>)>>);

#[async_trait::async_trait]
impl TemplateObjectStore for Object {
    async fn put_if_absent(&self, key: &str, bytes: &[u8]) -> Result<(), TemplateObjectError> {
        let mut stored = self.0.lock().unwrap();
        assert!(stored.is_none());
        *stored = Some((key.to_owned(), bytes.to_owned()));
        Ok(())
    }
    async fn get_bounded(&self, _: &str) -> Result<Vec<u8>, TemplateObjectError> {
        unreachable!()
    }
    async fn delete(&self, _: &str) -> Result<(), TemplateObjectError> {
        panic!("a possibly committed object must not be deleted")
    }
}

struct InsertFault<'a> {
    rows: MemorySwarmStore,
    object: &'a Object,
    committed: bool,
}

#[async_trait::async_trait]
impl TemplateStore for InsertFault<'_> {
    async fn create_template(&self, row: TemplateRow) -> Result<(), StoreError> {
        {
            let object = self.object.0.lock().unwrap();
            let (key, bytes) = object.as_ref().expect("对象必须先于 INSERT 完成");
            assert_eq!(key, &row.artifact.blob_key);
            assert_eq!(bundle_sha256(bytes), row.artifact.bundle_sha256);
            assert_eq!(bytes.len() as u64, row.artifact.bundle_bytes);
        }
        if self.committed {
            self.rows.create_template(row).await?;
        }
        Err(StoreError::Unavailable("injected write failure".into()))
    }

    async fn get_template(&self, id: &str) -> Result<Option<TemplateRow>, StoreError> {
        self.rows.get_template(id).await
    }
    async fn list_templates(&self, _: &ResourceWindow) -> Result<Vec<TemplateRow>, StoreError> {
        unreachable!()
    }
    async fn update_template_with_files(
        &self,
        _: &str,
        _: TemplatePatch,
        _: Option<TemplateReplacement<'_>>,
    ) -> Result<(TemplateRow, Option<String>), StoreError> {
        unreachable!()
    }
    async fn delete_retired_template_object(
        &self,
        _: &str,
        _: &str,
        _: &dyn TemplateObjectStore,
    ) -> Result<(), StoreError> {
        unreachable!()
    }
    async fn delete_template(&self, _: &str) -> Result<String, StoreError> {
        unreachable!()
    }
}

#[tokio::test]
async fn insert_fault_never_observes_an_unwritten_object_or_erases_a_possible_commit() {
    let files = TemplateBundle::new(vec![InlineSeedFile::new(
        "/workspace/p.bin".into(),
        vec![0xff],
    )
    .unwrap()])
    .unwrap();
    for committed in [false, true] {
        let object = Object::default();
        let rows = InsertFault {
            rows: MemorySwarmStore::new(),
            object: &object,
            committed,
        };
        let result = create_template(
            &rows,
            Some(&object),
            TemplateDefinition::default(),
            Some(&files),
        )
        .await;
        assert!(object.0.lock().unwrap().is_some());
        let stored = rows
            .rows
            .list_templates(&ResourceWindow::desc(1))
            .await
            .unwrap();
        if committed {
            assert_eq!(stored[0].object(), result.unwrap());
        } else {
            assert!(stored.is_empty());
            assert_eq!(result.unwrap_err().code(), ErrorCode::RegistryUnavailable);
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_delayed_cleanup_cannot_remove_a_reintroduced_bundle() {
    use crate::objects::{OpenDalTemplateObjectStore, TemplateObjectConfig};

    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().canonicalize().unwrap().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let config = TemplateObjectConfig::from_env_map(&workspace, |_| None).unwrap();
    let objects = OpenDalTemplateObjectStore::open(&config).unwrap();
    let store = MemorySwarmStore::new();
    let bundle = |byte| {
        TemplateBundle::new(vec![InlineSeedFile::new(
            "/workspace/file".into(),
            vec![byte],
        )
        .unwrap()])
        .unwrap()
    };
    let first = bundle(1);
    let second = bundle(2);
    let id = create_template(
        &store,
        Some(&objects),
        TemplateDefinition::default(),
        Some(&first),
    )
    .await
    .unwrap()
    .id;

    let (artifact, bytes) = prepare(&id, Some(&objects), &second).unwrap();
    let replacement = TemplateReplacement {
        artifact,
        object: Some((&objects, &bytes)),
    };
    let patch = TemplatePatch {
        updated_at: unix_now(),
        ..TemplatePatch::default()
    };
    let (_, retired) = store
        .update_template_with_files(&id, patch, Some(replacement))
        .await
        .unwrap();
    let retired = retired.unwrap();
    // 下一次更新先提交，把第一次更新排队清理的 key 变回 live。
    update_template(
        &store,
        Some(&objects),
        &id,
        TemplatePatch::default(),
        Some(&first),
    )
    .await
    .unwrap();
    store
        .delete_retired_template_object(&id, &retired, &objects)
        .await
        .unwrap();
    assert_eq!(
        store
            .get_template(&id)
            .await
            .unwrap()
            .unwrap()
            .artifact
            .blob_key,
        retired
    );
    assert_eq!(objects.get_bounded(&retired).await.unwrap(), first.encode());
}

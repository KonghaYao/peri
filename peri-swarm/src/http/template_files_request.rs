//! 模板文件入口只处理 wire 形状和错误字段；路径、base64 与布局由 bundle 合同校验。

use serde_json::{json, Value};

use crate::domain::template_bundle::{
    InlineSeedFile, TemplateBundle, TemplateBundleError, MAX_FILES, MAX_FILE_BYTES, MAX_TOTAL_BYTES,
};
use crate::domain::{ErrorCode, ErrorKind, SwarmError};

pub(super) fn template_files(value: &Value) -> Result<TemplateBundle, SwarmError> {
    let items = match value {
        Value::Null => &[][..],
        Value::Array(items) => items.as_slice(),
        _ => return Err(invalid("files", "files must be an array or null")),
    };
    if items.len() > MAX_FILES {
        return Err(limit(
            json!({"field": "files", "reason": "too_many_files", "maxFiles": MAX_FILES}),
        ));
    }

    let mut files = Vec::with_capacity(items.len());
    let mut total = 0;
    for (index, item) in items.iter().enumerate() {
        let field = format!("files[{index}]");
        let item = item
            .as_object()
            .ok_or_else(|| invalid(&field, "expected a file object"))?;
        let kind = item.get("type").and_then(Value::as_str);
        let known: &[&str] = match kind {
            Some("inline") => &["type", "path", "data"],
            Some("file_id") => &["type", "path", "file_id"],
            _ => {
                return Err(invalid(
                    &format!("{field}.type"),
                    "unknown template file type",
                ))
            }
        };
        if item.keys().any(|key| !known.contains(&key.as_str())) {
            return Err(SwarmError::new(
                ErrorKind::BadRequest,
                ErrorCode::UnknownField,
                "file object contains an unknown field",
            )
            .with_details(json!({"field": field})));
        }
        if kind == Some("file_id") {
            return Err(SwarmError::unsupported_contract_field(
                &field,
                "files_api_unavailable",
            ));
        }
        let required = |key| {
            item.get(key)
                .and_then(Value::as_str)
                .ok_or_else(|| invalid(&format!("{field}.{key}"), "expected a string"))
        };
        let file = InlineSeedFile::from_base64(required("path")?.to_owned(), required("data")?)
            .map_err(|error| match error {
                TemplateBundleError::FileTooLarge => limit(json!({"field": format!("{field}.data"), "reason": "file_too_large", "maxBytes": MAX_FILE_BYTES})),
                TemplateBundleError::InvalidPath => invalid(&format!("{field}.path"), "invalid template workspace path"),
                _ => invalid(&format!("{field}.data"), "expected canonical standard base64"),
            })?;
        total += file.data().len();
        if total > MAX_TOTAL_BYTES {
            return Err(limit(
                json!({"field": "files", "reason": "batch_too_large", "maxBytes": MAX_TOTAL_BYTES}),
            ));
        }
        files.push(file);
    }

    TemplateBundle::new(files).map_err(|error| {
        invalid(
            "files",
            match error {
                TemplateBundleError::DuplicatePath => "duplicate template workspace path",
                TemplateBundleError::ParentPathConflict => {
                    "template workspace file conflicts with a parent directory"
                }
                _ => "invalid template file set",
            },
        )
    })
}

fn invalid(field: &str, message: &'static str) -> SwarmError {
    SwarmError::new(ErrorKind::BadRequest, ErrorCode::InvalidRequest, message)
        .with_details(json!({"field": field}))
}

fn limit(details: Value) -> SwarmError {
    SwarmError::new(
        ErrorKind::PayloadTooLarge,
        ErrorCode::RequestTooLarge,
        "template files exceed the request limit",
    )
    .with_details(details)
}

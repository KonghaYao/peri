//! The MCP boundary samples a lease once. Unimplemented remote operations
//! cannot fall through to a handler configured with a host path.
use super::{
    target, Arc, CallToolRequestParams, CallToolResponse, CustomRequest, CustomResult, McpError,
    ReadResourceResponse, RequestContext, RoleServer, WorkspaceLease, WorkspaceMcpServer,
    WorkspaceResourceProvider, WorkspaceSlot, GIT_REF_RESOURCE_URI,
};
use rmcp::model::{CallToolResult, ContentBlock, ReadResourceResult, ResourceContents};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

#[path = "remote_files.rs"]
mod files;
#[path = "remote_shell.rs"]
mod shell;

fn invalid(error: impl std::fmt::Display) -> McpError {
    McpError::invalid_params(error.to_string(), None)
}
pub(super) fn complete(text: String, ok: bool) -> CallToolResult {
    let blocks = vec![ContentBlock::text(text)];
    if ok {
        CallToolResult::success(blocks)
    } else {
        CallToolResult::error(blocks)
    }
}

pub(super) struct EpochState {
    pub(super) epoch: u64,
    pub(super) git: Arc<super::GitWatchState>,
    pub(super) outputs: crate::output_store::OutputStore,
    pub(super) rewind: Arc<crate::rewind_snapshot::RewindSnapshots>,
    pub(super) write: Arc<dyn super::BaseTool>,
    pub(super) confined_write: Arc<dyn super::BaseTool>,
}

impl WorkspaceMcpServer {
    pub(super) fn git_state(&self, lease: &Option<WorkspaceLease>) -> Arc<super::GitWatchState> {
        if lease
            .as_ref()
            .is_some_and(|view| view.epoch != 0 || view.transport.is_some())
        {
            self.epoch_state(lease).git.clone()
        } else {
            self.git.clone()
        }
    }

    pub(super) fn epoch_state(&self, lease: &Option<WorkspaceLease>) -> Arc<EpochState> {
        let epoch = lease.as_ref().map_or(0, |v| v.epoch);
        let mut current = self.epoch_state.lock();
        if let Some(state) = current.as_ref().filter(|state| state.epoch == epoch) {
            return Arc::clone(state);
        }
        let state = Arc::new(EpochState {
            epoch,
            git: Arc::new(super::GitWatchState::new()),
            outputs: crate::output_store::OutputStore::new(),
            rewind: crate::rewind_snapshot::RewindSnapshots::new(),
            write: Arc::new(super::WriteFileTool::with_policy(&self.cwd, false)),
            confined_write: Arc::new(super::WriteFileTool::with_policy(&self.cwd, true)),
        });
        *current = Some(state.clone());
        state
    }

    #[must_use]
    pub fn with_workspace_slot(mut self, slot: Option<WorkspaceSlot>) -> Self {
        self.slot = slot;
        self
    }

    pub(super) fn workspace_lease(&self) -> Result<Option<WorkspaceLease>, McpError> {
        target::acquire(self.slot.as_ref()).map_err(invalid)
    }

    pub(super) fn provider_for(
        &self,
        lease: &Option<WorkspaceLease>,
    ) -> Result<Option<Arc<WorkspaceResourceProvider>>, McpError> {
        let Some(view) = target::remote(lease) else {
            return Ok(self.resource_provider());
        };
        let Some(provider) = self.resource_provider() else {
            return Ok(None);
        };
        let snapshot = view
            .instructions
            .clone()
            .ok_or_else(|| invalid("remote instructions unavailable"))?;
        Ok(Some(Arc::new(provider.for_remote(snapshot))))
    }

    pub(super) async fn call_remote(
        &self,
        view: WorkspaceLease,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
        supports_tasks: bool,
        owner: Option<&str>,
        thread_owner: Option<&str>,
    ) -> Result<CallToolResponse, McpError> {
        let input = Value::Object(request.arguments.unwrap_or_default());
        if request.name == "Bash" {
            return shell::execute(
                view,
                input,
                context.ct.clone(),
                self.shell_tasks.as_ref(),
                supports_tasks,
                owner,
                thread_owner,
            )
            .await;
        }
        if matches!(request.name.as_ref(), "Write" | "Edit") {
            let result =
                files::mutate(&view, request.name.as_ref(), &input, context.ct.clone()).await;
            return Ok(CallToolResponse::Complete(match result {
                Ok((message, snapshot)) => {
                    if let Some(id) =
                        peri_mcp_common::invocation::tool_call_id_from_meta(&context.meta)
                    {
                        self.epoch_state(&Some(view.clone()))
                            .rewind
                            .record(owner, &id, snapshot);
                    }
                    complete(message, true)
                }
                Err(error) => complete(error.to_string(), false),
            }));
        }
        let result = files::execute(&view, request.name.as_ref(), &input, context.ct.clone()).await;
        Ok(CallToolResponse::Complete(match result {
            Ok(content) => complete(content, true),
            Err(error) => complete(error.to_string(), false),
        }))
    }
}

pub(super) async fn git(
    view: &WorkspaceLease,
    cancel: CancellationToken,
) -> Result<Option<crate::git_watch::GitSnapshot>, McpError> {
    let out = target::run(
        view,
        "GIT_OPTIONAL_LOCKS=0 git rev-parse --is-inside-work-tree HEAD --abbrev-ref HEAD".into(),
        cancel,
        8192,
    )
    .await
    .map_err(invalid)?;
    match out.exit_code {
        0 => match crate::git_watch::parse_sample_stdout(&String::from_utf8_lossy(&out.stdout)) {
            crate::git_watch::SampleOutcome::Repository(snapshot) if snapshot.head.is_ascii() => {
                Ok(Some(snapshot))
            }
            _ => Err(invalid("invalid Git snapshot")),
        },
        128 => Ok(None),
        _ => Err(invalid("Git unavailable on target")),
    }
}

pub(super) async fn git_ref(
    view: &WorkspaceLease,
    cancel: CancellationToken,
) -> Result<ReadResourceResponse, McpError> {
    let text = git(view, cancel)
        .await?
        .as_ref()
        .map(crate::git_watch::snapshot_text)
        .unwrap_or_default();
    Ok(ReadResourceResponse::Complete(ReadResourceResult::new(
        vec![ResourceContents::text(text, GIT_REF_RESOURCE_URI)],
    )))
}

pub(super) async fn custom(
    view: &WorkspaceLease,
    request: CustomRequest,
    cancel: CancellationToken,
) -> Result<CustomResult, McpError> {
    let params = request.params.unwrap_or_default();
    let path = || {
        params["path"]
            .as_str()
            .ok_or_else(|| invalid("missing path"))
    };
    let bytes = |path: &str| target::checked_path(view, path).map_err(invalid);
    match request.method.as_str() {
        "workspace/gitBranch" => Ok(CustomResult::new(
            json!({"branch":git(view,cancel).await?.map(|snapshot|snapshot.branch)}),
        )),
        "workspace/readText" | "workspace/readMention" => {
            let path = path()?;
            if request.method == "workspace/readMention" {
                if path.starts_with('/') {
                    return Err(invalid("absolute mention path rejected"));
                }
                let names = files::directory(view, bytes(path)?, Some(1), cancel.clone())
                    .await
                    .map_err(invalid)?;
                if let Some(items) = names {
                    let content = items
                        .iter()
                        .take(100)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("\n");
                    return Ok(CustomResult::new(
                        json!({"path":path,"content":content,"isDir":true,"truncated":items.len()>100,"lineStart":null,"lineEnd":null}),
                    ));
                }
            }
            let content = target::read(view, path, 32 * 1024 * 1024, cancel)
                .await
                .map_err(invalid)?
                .ok_or_else(|| invalid("workspace path missing"))?;
            if request.method == "workspace/readMention" {
                return crate::file_observation::remote_mention(path, &params, &content);
            }
            let text = String::from_utf8(content).map_err(invalid)?;
            Ok(CustomResult::new(json!({"text":text})))
        }
        crate::image::READ_IMAGE_METHOD => {
            let read: crate::image::ReadImageRequest =
                serde_json::from_value(params).map_err(invalid)?;
            let data = target::read(
                view,
                &read.path,
                read.max_size.min(crate::image::MAX_IMAGE_BYTES),
                cancel,
            )
            .await
            .map_err(invalid)?;
            let image = data
                .ok_or(crate::image::ImageReadError::NotFound)
                .and_then(|bytes| crate::image::encode_image(&bytes));
            Ok(CustomResult::new(
                serde_json::to_value(image).map_err(invalid)?,
            ))
        }
        _ => Err(invalid("operation unavailable for remote workspace")),
    }
}

use crate::{
    domain::actors_conflict,
    factory::{COORDINATOR, HUMAN},
    input::{invalid, BoardInstanceInput, Result as BoardResult},
    schema,
};
use peri_acp_types::builtin_mcp::{capability_tool, BOARD_CONSUMER_META_KEY, BOARD_HUMAN_META_KEY};
use peri_mcp_common::invocation::{initiator_session_id_from_meta, INVOCATION_META_KEY};
use rmcp::{
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListResourceTemplatesResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
        ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, RequestMetaObject,
        Resource, ResourceContents, ServerCapabilities, ServerConfig, SubscriptionFilter,
    },
    service::{RequestContext, RoleServer, SubscriptionContext},
    ErrorData as McpError, ServerHandler,
};
use serde_json::{json, Value};

pub const CHANGES_URI: &str = "board://changes";

#[derive(Clone, Debug)]
pub struct BoardMcpServer {
    input: BoardInstanceInput,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Caller {
    Consumer,
    Human,
    Coordinator,
}

impl BoardMcpServer {
    pub fn new(input: BoardInstanceInput) -> Self {
        Self { input }
    }

    fn authorize(&self, name: &str, meta: &RequestMetaObject) -> Result<Caller, McpError> {
        let denied = || McpError::invalid_params("unauthorized board invocation", None);
        let declared = capability_tool("board", name).map_err(|_| denied())?;
        if declared.original_name != name {
            return Err(denied());
        }
        let fields = &meta.0 .0;
        let consumer = fields.get(BOARD_CONSUMER_META_KEY);
        let human = fields.get(BOARD_HUMAN_META_KEY);
        let model = fields.get(INVOCATION_META_KEY);
        let session = &self.input.0.session;
        match (consumer, human, model) {
            (Some(token), None, None)
                if !declared.model_visible
                    && token.as_str() == Some(self.input.consumer_token().as_str()) =>
            {
                Ok(Caller::Consumer)
            }
            (None, Some(s), None)
                if s.as_str() == Some(session.as_str())
                    && matches!(name, "BoardStatus" | "BoardMessage" | "BoardControl") =>
            {
                Ok(Caller::Human)
            }
            (None, None, Some(_))
                if declared.model_visible
                    && initiator_session_id_from_meta(meta).as_deref()
                        == Some(session.as_str()) =>
            {
                Ok(Caller::Coordinator)
            }
            _ => Err(denied()),
        }
    }

    async fn invoke(&self, name: &str, mut args: Value, caller: Caller) -> BoardResult<Value> {
        if name == "BoardClose" {
            self.input.close().await?;
            return Ok(json!({"closed":true}));
        }
        if args
            .as_object()
            .is_none_or(|m| m.keys().any(|k| k.starts_with('_')))
        {
            return Err(invalid("reserved board metadata"));
        }
        if name == "BoardStatus" && args["view"] == "result" && caller != Caller::Coordinator {
            return Err(invalid("unauthorized board result view"));
        }
        let project = self.input.project().await?;
        let mut state = project.state.lock().await;
        let binding = &self.input.0;
        binding.ensure_open()?;
        let session = binding.session.as_str();
        let domain = &project.domain;
        state.factory.refresh_if_needed(domain).await?;
        args["_session"] = json!(session);
        args["_employees"] = state.factory.employees();
        if matches!(name, "BoardPoll" | "BoardClaim") {
            args["_answering"] = json!(state.answering());
        }
        if caller == Caller::Consumer {
            state.check_generation(binding)?;
        }
        if matches!(name, "BoardPlan" | "BoardClaim") && !state.owns(binding) {
            return Err(invalid("board consumer is not ready; no work started"));
        }
        if caller == Caller::Human
            && name == "BoardControl"
            && !matches!(args["action"].as_str(), Some("unblock" | "reopen"))
        {
            return Err(invalid("unsupported interactive control"));
        }
        let result = match name {
            "BoardConsumerReady" => {
                let ready = args["ready"]
                    .as_bool()
                    .ok_or_else(|| invalid("missing ready flag"))?;
                if ready {
                    // A replaced owner cannot advertise itself as ready.
                    domain.transact(|_, _| Ok(())).await?;
                }
                state.ready(binding, ready)?;
                return Ok(json!({"ready":ready}));
            }
            "BoardStatus" if args["view"] == "inbox" => state.factory.inbox(domain, &args).await?,
            "BoardStatus" if args["view"] == "members" => {
                state.factory.members(domain, &json!({})).await?
            }
            "BoardMembers" => state.factory.members(domain, &args).await?,
            "BoardMessage" | "BoardReport" => {
                let profile = if caller == Caller::Human {
                    HUMAN
                } else {
                    COORDINATOR
                };
                state
                    .factory
                    .post(domain, &args, profile, name == "BoardReport")
                    .await?
            }
            "BoardPoll" => {
                let mut result = domain.call(name, &args, COORDINATOR).await?;
                state.factory.poll(domain, session, &mut result).await?;
                let busy = result["_busy"].take();
                if let Some(fields) = result.as_object_mut() {
                    fields.remove("_busy");
                }
                if let Some(items) = result["deliveries"].as_array_mut() {
                    items.retain(|item| {
                        let Some(actor) = item["actor"].as_str().filter(|p| *p != COORDINATOR)
                        else {
                            return true;
                        };
                        !busy.as_array().is_some_and(|list| {
                            list.iter()
                                .filter_map(Value::as_str)
                                .any(|busy| actors_conflict(busy, actor))
                        }) && item["id"]
                            .as_str()
                            .is_some_and(|id| state.reserve_answer(actor, id, binding))
                    });
                }
                return Ok(result);
            }
            "BoardDeliveryAck" => {
                let reply = state.factory.ack(domain, session, &args).await?;
                state.release_answer(binding, args["id"].as_str());
                reply
            }
            _ => domain.call(name, &args, COORDINATOR).await?,
        };
        let read = matches!(name, "BoardStatus" | "BoardRenew")
            || (name == "BoardMembers" && args["action"] == "list");
        if !read {
            project.updates.send_modify(|v| *v = v.wrapping_add(1));
        }
        Ok(result)
    }
}

impl ServerHandler for BoardMcpServer {
    fn get_info(&self) -> ServerConfig {
        let caps = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .enable_resources_subscribe()
            .build();
        ServerConfig::new(caps).with_server_info(Implementation::new(
            "peri-mcp-board",
            env!("CARGO_PKG_VERSION"),
        ))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(schema::tools()))
    }

    async fn call_tool(
        &self,
        req: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let caller = self.authorize(&req.name, &ctx.meta)?;
        let args = Value::Object(req.arguments.unwrap_or_default());
        // Retries use the original request, claim or delivery ID.
        let response = match self.invoke(&req.name, args, caller).await {
            Ok(v) => CallToolResult::success(vec![ContentBlock::text(v.to_string())]),
            Err(e) => CallToolResult::error(vec![ContentBlock::text(e.to_string())]),
        };
        Ok(CallToolResponse::Complete(response))
    }

    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        Ok(ListResourcesResult::with_all_items(vec![Resource::new(
            CHANGES_URI,
            "Board invalidation signal",
        )
        .with_mime_type("application/json")]))
    }

    async fn list_resource_templates(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        Ok(ListResourceTemplatesResult::with_all_items(Vec::new()))
    }

    async fn read_resource(
        &self,
        req: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        if req.uri != CHANGES_URI {
            return Err(McpError::resource_not_found("unknown board resource", None));
        }
        let p = self
            .input
            .project()
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let version = *p.updates.borrow();
        Ok(ReadResourceResponse::Complete(ReadResourceResult::new(
            vec![
                ResourceContents::text(json!({"version":version}).to_string(), req.uri)
                    .with_mime_type("application/json"),
            ],
        )))
    }

    fn accepted_subscription_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        requested
            .resource_subscriptions
            .as_ref()?
            .iter()
            .any(|u| u == CHANGES_URI)
            .then(|| {
                SubscriptionFilter::builder()
                    .resource_subscriptions([CHANGES_URI.to_string()])
                    .build()
            })
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), McpError> {
        let mut changes = self
            .input
            .project()
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?
            .updates
            .subscribe();
        loop {
            tokio::select! {
                _=context.cancelled()=>break,
                result=changes.changed()=>{
                    if result.is_err() || context.sink().notify_resource_updated(CHANGES_URI.to_owned()).await.is_err(){break;}
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "board_test.rs"]
mod tests;

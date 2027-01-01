//! LangfuseBridge 双 producer 集成测试（C11/C12）。
//!
//! 框架：共享 `Arc<Mutex<LangfuseTracer>>` + 两个 `LangfuseBridge`（bridge1 带
//! `main_agent_id`、bridge2 不带），模拟主/subagent 两个独立 forwarder。
//! 两个 producer 直接调 `process_render_event`/`process_observe_event`
//! （不经 tokio channel、不依赖 yield_now，顺序完全可控），经
//! `FakeLangfuseSession` 收集全部 `IngestionEvent`，构造观测图（obs id → parent id）
//! 后断言：
//!
//! - child stage 的 parent 链为该 child AGENT obs；child LLM/tool 不指向主 agent-run
//! - child AGENT `start ≤ 最早 child 事件` 且 `end ≥ 最晚 child 事件`（无 17ms 空壳）
//! - 每 obs 仅一次终态 Create，parent 冻结不漂移
//! - 图无环；主 agent 既有结构（agent-run → stage → tool-batch）不变
//! - C12 乱序矩阵：Start 先/后于父 ToolStart、Stop 先/后于 ToolEnded、
//!   Start 丢失、Stop 丢失、缓存溢出 → 对应降级断言

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use langfuse_client::types::ObservationType;
use langfuse_client::IngestionEvent;
use parking_lot::Mutex;
use peri_acp_types::identity::AgentId;
use peri_acp_types::identity::AttemptId;
use peri_agent::agent::events::{Stage, StageStatus};
use peri_agent::agent::events_v2::{ObserveEvent, RenderEvent};
use peri_agent::agent::LangfuseBridgeLike;

use crate::langfuse::bridge::LangfuseBridge;
use crate::langfuse::config::LangfuseConfig;
use crate::langfuse::fake_session::FakeLangfuseSession;
use crate::langfuse::tracer::LangfuseTracer;

/// 固定可预测的 agent id（child_thread_id 收敛后的同一值语义）
fn child_id(n: u128) -> AgentId {
    AgentId::from_uuid(uuid::Uuid::from_u128(
        0x2222_2222_2222_2222_2222_2222_2222_2222 + n,
    ))
}

/// 双 producer 测试框架。
struct Harness {
    /// 主 agent forwarder 的 bridge（带 main_agent_id）
    b1: LangfuseBridge,
    /// subagent forwarder 的 bridge（不带 main_agent_id，与生产 bridge2 一致）
    b2: LangfuseBridge,
    session: Arc<FakeLangfuseSession>,
    tracer: Arc<Mutex<LangfuseTracer>>,
    turn: AttemptId,
    main: AgentId,
}

fn harness() -> Harness {
    let session = FakeLangfuseSession::new("sess_bridge");
    let config = LangfuseConfig {
        public_key: None,
        secret_key: None,
        host: "https://cloud.langfuse.com".to_string(),
        trace_sampling: 1.0,
        error_span_always: true,
        batch_max_events: 50,
        batch_flush_interval_secs: 10,
        user_id: None,
        ..Default::default()
    };
    let tracer = Arc::new(Mutex::new(LangfuseTracer::new(
        session.clone(),
        "sess_bridge".to_string(),
        config,
    )));
    let main = AgentId::from_uuid(uuid::Uuid::from_u128(
        0x1111_1111_1111_1111_1111_1111_1111_1111,
    ));
    let b1 = LangfuseBridge::new(
        tracer.clone(),
        "main-provider".to_string(),
        Some(main.to_string()),
    );
    let b2 = LangfuseBridge::new(tracer.clone(), "sub-provider".to_string(), None);
    Harness {
        b1,
        b2,
        session,
        tracer,
        turn: AttemptId::new(),
        main,
    }
}

impl Harness {
    // ── 主 agent 事件（bridge1：render + observe 双通道） ──────────────────────

    fn main_stage_start(&self, stage: Stage) {
        self.b1.process_observe_event(&ObserveEvent::StageStarted {
            attempt_id: self.turn.clone(),
            agent_id: self.main,
            stage,
        });
    }

    fn main_stage_end(&self, stage: Stage, status: StageStatus) {
        self.b1.process_observe_event(&ObserveEvent::StageEnded {
            attempt_id: self.turn.clone(),
            agent_id: self.main,
            stage,
            status,
            duration_ms: 1,
        });
    }

    fn main_llm_start(&self, step: usize) {
        self.b1.process_observe_event(&ObserveEvent::LlmCallStart {
            attempt_id: self.turn.clone(),
            agent_id: self.main,
            step,
            messages: Arc::new(Vec::new()),
            tools: Vec::new(),
        });
    }

    fn main_llm_end(&self, step: usize, output: &str) {
        self.b1.process_observe_event(&ObserveEvent::LlmCallEnd {
            attempt_id: self.turn.clone(),
            agent_id: self.main,
            step,
            model: "claude-4.7".to_string(),
            output: output.to_string(),
            usage: Some(peri_model::TokenUsage::new(0, 0)),
            request_id: None,
        });
    }

    fn main_tool_start(&self, tool_call_id: &str, name: &str) {
        self.b1.process_render_event(&RenderEvent::ToolStarted {
            attempt_id: self.turn.clone(),
            agent_id: self.main,
            tool_call_id: tool_call_id.to_string(),
            name: name.to_string(),
            input: serde_json::json!({}),
            origin_message_id: None,
            origin_readable: None,
        });
    }

    fn main_tool_end(&self, tool_call_id: &str) {
        self.b1.process_render_event(&RenderEvent::ToolEnded {
            images: Vec::new(),
            attempt_id: self.turn.clone(),
            agent_id: self.main,
            tool_call_id: tool_call_id.to_string(),
            name: "Agent".to_string(),
            output: "dispatched".to_string(),
            is_error: false,
            subagent_failure: None,
        });
    }

    // ── subagent 事件（bridge2：child 自己的 render + observe 通道） ───────────

    fn child_start(&self, child: AgentId, name: &str, is_background: bool) {
        self.b2.process_observe_event(&ObserveEvent::SubagentStart {
            attempt_id: self.turn.clone(),
            agent_id: self.main,
            child_agent_id: child,
            agent_name: name.to_string(),
            is_background,
            parent_tool_call_id: None,
        });
    }

    fn child_stop(&self, child: AgentId, result: &str) {
        self.b2.process_observe_event(&ObserveEvent::SubagentStop {
            attempt_id: self.turn.clone(),
            agent_id: self.main,
            child_agent_id: child,
            agent_name: "fork".to_string(),
            result: result.to_string(),
            is_error: false,
            subagent_failure: None,
        });
    }

    fn child_stage_start(&self, child: AgentId, stage: Stage) {
        self.b2.process_observe_event(&ObserveEvent::StageStarted {
            attempt_id: self.turn.clone(),
            agent_id: child,
            stage,
        });
    }

    fn child_stage_end(&self, child: AgentId, stage: Stage, status: StageStatus) {
        self.b2.process_observe_event(&ObserveEvent::StageEnded {
            attempt_id: self.turn.clone(),
            agent_id: child,
            stage,
            status,
            duration_ms: 1,
        });
    }

    fn child_llm_start(&self, child: AgentId, step: usize) {
        self.b2.process_observe_event(&ObserveEvent::LlmCallStart {
            attempt_id: self.turn.clone(),
            agent_id: child,
            step,
            messages: Arc::new(Vec::new()),
            tools: Vec::new(),
        });
    }

    fn child_llm_end(&self, child: AgentId, step: usize, output: &str) {
        self.b2.process_observe_event(&ObserveEvent::LlmCallEnd {
            attempt_id: self.turn.clone(),
            agent_id: child,
            step,
            model: "claude-4.7".to_string(),
            output: output.to_string(),
            usage: Some(peri_model::TokenUsage::new(0, 0)),
            request_id: None,
        });
    }

    fn child_tool_start(&self, child: AgentId, tool_call_id: &str, name: &str) {
        self.b2.process_render_event(&RenderEvent::ToolStarted {
            attempt_id: self.turn.clone(),
            agent_id: child,
            tool_call_id: tool_call_id.to_string(),
            name: name.to_string(),
            input: serde_json::json!({}),
            origin_message_id: None,
            origin_readable: None,
        });
    }

    fn child_tool_end(&self, child: AgentId, tool_call_id: &str) {
        self.b2.process_render_event(&RenderEvent::ToolEnded {
            images: Vec::new(),
            attempt_id: self.turn.clone(),
            agent_id: child,
            tool_call_id: tool_call_id.to_string(),
            name: "Bash".to_string(),
            output: "ok".to_string(),
            is_error: false,
            subagent_failure: None,
        });
    }

    /// on_turn_end（主 turn 结束；内部 spawn，调用方需在 tokio runtime 内）
    fn turn_end(&self) {
        drop(
            self.tracer
                .lock()
                .on_turn_end(peri_acp_types::session::AttemptTelemetryOutcome::Completed),
        );
    }
}

// ── 观测图断言工具 ─────────────────────────────────────────────────────────────

/// 观测图：(obs/span/generation id → parent id)。
///
/// 同一 id 出现多次（ObservationCreate+ObservationCreate 配对）时 parent 必须一致，
/// 不一致即"parent 漂移"，直接 fail——即"每 obs 至多一个 parent"。
fn build_graph(events: &[IngestionEvent]) -> HashMap<String, Option<String>> {
    assert!(!events.iter().any(|event| matches!(
        event,
        IngestionEvent::ObservationUpdate { .. }
            | IngestionEvent::SpanUpdate { .. }
            | IngestionEvent::GenerationUpdate { .. }
            | IngestionEvent::SessionCreate { .. }
    )));
    let mut map: HashMap<String, Option<String>> = HashMap::new();
    for e in events {
        let (id, parent) = match e {
            IngestionEvent::ObservationCreate { body, .. } => {
                (body.id.clone(), body.parent_observation_id.clone())
            }
            IngestionEvent::SpanCreate { body, .. } | IngestionEvent::SpanUpdate { body, .. } => {
                (body.id.clone(), body.parent_observation_id.clone())
            }
            IngestionEvent::GenerationCreate { body, .. } => {
                (body.id.clone(), body.parent_observation_id.clone())
            }
            _ => continue,
        };
        if let Some(id) = id {
            if let Some(existing) = map.get(&id) {
                assert_eq!(
                    existing, &parent,
                    "obs {id} 出现多个 parent（create/update 漂移）"
                );
            }
            map.insert(id, parent);
        }
    }
    map
}

/// 图无环：每个 obs 沿 parent 链必须有界且不回自身。
fn assert_acyclic(graph: &HashMap<String, Option<String>>) {
    for (id, parent) in graph {
        let mut cur = parent.clone();
        let mut hops = 0;
        while let Some(p) = cur {
            assert!(hops < 32, "obs {id} 的 parent 链过长（疑似环）");
            assert_ne!(&p, id, "检测到环：obs {id} 的 parent 链回到自身");
            cur = graph.get(&p).cloned().flatten();
            hops += 1;
        }
    }
}

/// 沿 parent 链从 `node` 出发：在遇到 `forbidden` 之前到达 `target` → true。
///
/// 用于"child 内容必须先归 child AGENT obs，不得先指向主 agent-run"。
/// 链途经 forbidden（如主 Act span → agent-run）不算失败——只要求先到 target。
fn chain_reaches_before(
    graph: &HashMap<String, Option<String>>,
    node: &str,
    target: &str,
    forbidden: &str,
) -> bool {
    let mut cur = graph.get(node).cloned().flatten();
    let mut hops = 0;
    while let Some(p) = cur {
        assert!(hops < 32, "obs {node} 的 parent 链过长（疑似环）");
        if p == target {
            return true;
        }
        if p == forbidden {
            return false;
        }
        cur = graph.get(&p).cloned().flatten();
        hops += 1;
    }
    false
}

/// 提取 obs/span/generation 的 (start_time, end_time)（按 id 合并 create/update）。
fn obs_time_range(events: &[IngestionEvent], id: &str) -> (Option<String>, Option<String>) {
    let mut start = None;
    let mut end = None;
    for e in events {
        let (oid, st, et) = match e {
            IngestionEvent::ObservationCreate { body, .. } => (
                body.id.clone(),
                body.start_time.clone(),
                body.end_time.clone(),
            ),
            IngestionEvent::SpanCreate { body, .. } | IngestionEvent::SpanUpdate { body, .. } => (
                body.id.clone(),
                body.start_time.clone(),
                body.end_time.clone(),
            ),
            IngestionEvent::GenerationCreate { body, .. } => (
                body.id.clone(),
                body.start_time.clone(),
                body.end_time.clone(),
            ),
            _ => continue,
        };
        if oid.as_deref() == Some(id) {
            if let Some(s) = st {
                start = Some(s);
            }
            if let Some(e) = et {
                end = Some(e);
            }
        }
    }
    (start, end)
}

fn parse_time(s: &str) -> chrono::DateTime<chrono::FixedOffset> {
    chrono::DateTime::parse_from_rfc3339(s).expect("rfc3339 时间")
}

/// subagent AGENT 完整观测列表：(id, parent, start_time)。
/// 过滤主 agent-run（name == "agent-run"），只统计 subagent 的 AGENT obs。
fn agent_obs_creates(events: &[IngestionEvent]) -> Vec<(String, Option<String>, Option<String>)> {
    events
        .iter()
        .filter_map(|e| {
            if let IngestionEvent::ObservationCreate { body, .. } = e {
                if body.r#type == ObservationType::Agent
                    && body.name.as_deref() != Some("agent-run")
                {
                    return Some((
                        body.id.clone().unwrap_or_default(),
                        body.parent_observation_id.clone(),
                        body.start_time.clone(),
                    ));
                }
            }
            None
        })
        .collect()
}

/// subagent AGENT 完整终态列表：(id, end_time, metadata)。
fn agent_obs_completions(
    events: &[IngestionEvent],
) -> Vec<(String, Option<String>, Option<serde_json::Value>)> {
    events
        .iter()
        .filter_map(|e| {
            if let IngestionEvent::ObservationCreate { body, .. } = e {
                if body.r#type == ObservationType::Agent
                    && body.name.as_deref() != Some("agent-run")
                {
                    return Some((
                        body.id.clone().unwrap_or_default(),
                        body.end_time.clone(),
                        body.metadata.clone(),
                    ));
                }
            }
            None
        })
        .collect()
}

/// 按 name 找 span 事件（stage/batch 等）：(id, parent)
fn span_by_name(events: &[IngestionEvent], name: &str) -> Option<(String, Option<String>)> {
    events.iter().find_map(|e| {
        if let IngestionEvent::SpanCreate { body, .. } = e {
            if body.name.as_deref() == Some(name) {
                return Some((
                    body.id.clone().unwrap_or_default(),
                    body.parent_observation_id.clone(),
                ));
            }
        }
        None
    })
}

/// 观测事件引用：(id, parent, start_time, end_time)
type ObsRef = (String, Option<String>, Option<String>, Option<String>);

/// 按 name 找工具 observation：(id, parent, start, end)
fn tool_obs_by_name(events: &[IngestionEvent], name: &str) -> Option<ObsRef> {
    events.iter().find_map(|e| {
        if let IngestionEvent::ObservationCreate { body, .. } = e {
            if body.r#type == ObservationType::Tool && body.name.as_deref() == Some(name) {
                return Some((
                    body.id.clone().unwrap_or_default(),
                    body.parent_observation_id.clone(),
                    body.start_time.clone(),
                    body.end_time.clone(),
                ));
            }
        }
        None
    })
}

/// 按 output 文本找 generation：(id, parent, start, end)
fn generation_by_output(events: &[IngestionEvent], output: &str) -> Option<ObsRef> {
    events.iter().find_map(|e| {
        if let IngestionEvent::GenerationCreate { body, .. } = e {
            let text = body
                .output
                .as_ref()
                .and_then(|o| o.get("text"))
                .and_then(|t| t.as_str());
            if text == Some(output) {
                return Some((
                    body.id.clone().unwrap_or_default(),
                    body.parent_observation_id.clone(),
                    body.start_time.clone(),
                    body.end_time.clone(),
                ));
            }
        }
        None
    })
}

/// 断言 child AGENT obs 时间窗包含全部 child 内容事件：
/// `start ≤ 最早 child 事件 start` 且 `end ≥ 最晚 child 事件 end`（无 17ms 空壳）。
fn assert_agent_time_contains(
    events: &[IngestionEvent],
    agent_obs_id: &str,
    child_content_ids: &[&str],
) {
    let (a_start, a_end) = obs_time_range(events, agent_obs_id);
    let a_start = a_start.expect("AGENT obs 应有 start_time");
    let a_end = a_end.expect("AGENT obs 应有 end_time（已关闭）");
    let mut earliest: Option<String> = None;
    let mut latest: Option<String> = None;
    for id in child_content_ids {
        let (s, e) = obs_time_range(events, id);
        if let Some(s) = s {
            if earliest
                .as_deref()
                .is_none_or(|v| parse_time(&s) < parse_time(v))
            {
                earliest = Some(s);
            }
        }
        if let Some(e) = e {
            if latest
                .as_deref()
                .is_none_or(|v| parse_time(&e) > parse_time(v))
            {
                latest = Some(e);
            }
        }
    }
    if let Some(earliest) = earliest {
        assert!(
            parse_time(&a_start) <= parse_time(&earliest),
            "AGENT obs start({a_start}) 应 ≤ 最早 child 事件 start({earliest})（无空壳）"
        );
    }
    if let Some(latest) = latest {
        assert!(
            parse_time(&a_end) >= parse_time(&latest),
            "AGENT obs end({a_end}) 应 ≥ 最晚 child 事件 end({latest})"
        );
    }
}

/// 断言主 agent 既有结构不变：agent-run → 主 stage span → 主 tool-batch → 工具 obs。
/// 返回 (主 stage span id, 主 tool-batch span id)。
fn assert_main_structure(
    graph: &HashMap<String, Option<String>>,
    events: &[IngestionEvent],
    main_obs: &str,
) -> (String, String) {
    // 主 Act stage span：parent 直接为 agent-run 且 name 为 stage-act
    // （subagent 的 stage 挂各自 AGENT obs，不直接挂 agent-run）
    let main_stage = events
        .iter()
        .filter_map(|e| {
            if let IngestionEvent::SpanCreate { body, .. } = e {
                if body.name.as_deref() == Some("stage-act")
                    && body.parent_observation_id.as_deref() == Some(main_obs)
                {
                    return body.id.clone();
                }
            }
            None
        })
        .next()
        .expect("主 stage-act span 应上报且 parent=agent-run");
    assert_eq!(
        graph.get(&main_stage).and_then(|p| p.clone()),
        Some(main_obs.to_string()),
        "主 stage-act 应直接挂 agent-run"
    );

    // 主 tool-batch：name == "tool-batch" 且 parent = 主 stage span
    let batch_id = events
        .iter()
        .filter_map(|e| {
            if let IngestionEvent::SpanCreate { body, .. } = e {
                if body.name.as_deref() == Some("tool-batch")
                    && body.parent_observation_id.as_deref() == Some(main_stage.as_str())
                {
                    return body.id.clone();
                }
            }
            None
        })
        .next()
        .expect("主 tool-batch 应挂主 stage span");

    // 主工具 obs：ObservationCreate(Tool) 且 parent = 主 tool-batch
    let has_main_tool = events.iter().any(|e| {
        if let IngestionEvent::ObservationCreate { body, .. } = e {
            body.r#type == ObservationType::Tool
                && body.parent_observation_id.as_deref() == Some(batch_id.as_str())
        } else {
            false
        }
    });
    assert!(has_main_tool, "主工具 obs 应挂主 tool-batch");
    (main_stage, batch_id)
}

// ── C11：正常顺序全链路（图断言全通过） ────────────────────────────────────────

/// 主 Act → 主 ToolStart(Agent) → child Start → child stage/llm/tool →
/// 主 ToolEnded → child Stop → 主 Act end → turn end。
///
/// 断言：child stage parent 链为该 child AGENT obs；child LLM/tool 不指向
/// 主 agent-run；AGENT start ≤ 最早 child 事件 且 end ≥ 最晚 child 事件；
/// 每 obs 至多一个 parent；图无环；主 agent 既有结构不变。
#[tokio::test]
async fn test_ordered_flow_graph() {
    let h = harness();
    h.main_stage_start(Stage::Act); // 主 Act stage（AGENT obs 的冻结父）
    h.main_tool_start("call_agent", "Agent"); // ① 父 ToolStart：invocation 登记
    h.child_start(child_id(1), "fork", false); // ② Start：join → AGENT obs create
    h.child_stage_start(child_id(1), Stage::Reason); // ③ child stage
    std::thread::sleep(Duration::from_millis(2));
    h.child_llm_start(child_id(1), 0);
    h.child_llm_end(child_id(1), 0, "analysis");
    h.child_tool_start(child_id(1), "call_bash", "Bash");
    h.child_tool_end(child_id(1), "call_bash");
    h.child_stage_end(child_id(1), Stage::Reason, StageStatus::Done);
    h.main_tool_end("call_agent"); // ⑥ 父 ToolEnded：只结束记录，不关 child
    h.child_stop(child_id(1), "done"); // ⑦ Stop：关闭 AGENT obs
    h.main_stage_end(Stage::Act, StageStatus::Done);
    h.turn_end();
    tokio::task::yield_now().await;

    let events = h.session.events_snapshot();
    let graph = build_graph(&events);
    assert_acyclic(&graph);
    let main_obs = h.tracer.lock().agent_observation_id.clone();

    // child AGENT obs：恰好一个，parent = 主 Act stage span
    let creates = agent_obs_creates(&events);
    assert_eq!(creates.len(), 1, "应恰好一个 child AGENT obs");
    let (child_obs, child_parent, _) = creates[0].clone();
    let (main_stage, _) = assert_main_structure(&graph, &events, &main_obs);
    assert_eq!(
        child_parent.as_deref(),
        Some(main_stage.as_str()),
        "AGENT obs parent 应为 join 时冻结的主 Act stage span"
    );

    // child stage：parent = child AGENT obs
    let (reason_span, reason_parent) =
        span_by_name(&events, "stage-reason").expect("child stage span 应上报");
    assert_eq!(
        reason_parent.as_deref(),
        Some(child_obs.as_str()),
        "child stage 应挂 child AGENT obs"
    );
    // child LLM：parent = child stage（不指向主 agent-run）
    let (gen_id, gen_parent, _, _) =
        generation_by_output(&events, "analysis").expect("child generation 应上报");
    assert_eq!(
        gen_parent.as_deref(),
        Some(reason_span.as_str()),
        "child LLM 应挂 child stage"
    );
    // child 工具：挂 child 自己的 tool-batch（parent 链到 child stage）
    let (bash_id, bash_parent, _, _) =
        tool_obs_by_name(&events, "Bash").expect("child 工具 obs 应上报");
    let (child_batch, child_batch_parent) = events
        .iter()
        .filter_map(|e| {
            if let IngestionEvent::SpanCreate { body, .. } = e {
                if body.name.as_deref() == Some("tool-batch")
                    && body.parent_observation_id.as_deref() == Some(reason_span.as_str())
                {
                    return Some((
                        body.id.clone().unwrap_or_default(),
                        body.parent_observation_id.clone(),
                    ));
                }
            }
            None
        })
        .next()
        .expect("child 应有自己的 tool-batch");
    assert_eq!(
        bash_parent.as_deref(),
        Some(child_batch.as_str()),
        "child 工具应挂 child 的 tool-batch"
    );
    assert_eq!(
        child_batch_parent.as_deref(),
        Some(reason_span.as_str()),
        "child tool-batch 应挂 child stage"
    );

    // child LLM/tool 不指向主 agent-run：parent 链先到 child AGENT obs
    assert!(
        chain_reaches_before(&graph, &gen_id, &child_obs, &main_obs),
        "child LLM 应先归 child AGENT obs"
    );
    assert!(
        chain_reaches_before(&graph, &bash_id, &child_obs, &main_obs),
        "child 工具应先归 child AGENT obs"
    );
    // 直接挂 agent-run 的只有主 stage span
    assert_eq!(
        graph
            .iter()
            .filter(|(_, p)| p.as_deref() == Some(main_obs.as_str()))
            .count(),
        1,
        "除主 stage span 外无任何 obs 直接挂 agent-run"
    );

    // 时间窗：AGENT start ≤ 最早 child 事件，end ≥ 最晚 child 事件（无 17ms 空壳）
    assert_agent_time_contains(
        &events,
        &child_obs,
        &[reason_span.as_str(), gen_id.as_str(), bash_id.as_str()],
    );

    // AGENT obs 关闭且 end ≥ 最晚 child 事件
    let completions = agent_obs_completions(&events);
    assert_eq!(completions.len(), 1, "Stop 后 AGENT obs 应恰好关闭一次");
    assert_eq!(completions[0].0, child_obs);
}

// ── C11：纯主 agent 事件流 → 主结构不变 ───────────────────────────────────────

/// 无任何 subagent 事件：主 agent 既有图结构（agent-run → stage → tool-batch）
/// 与重构前一致，且不产生任何 AGENT obs。
#[tokio::test]
async fn test_main_structure_unchanged() {
    let h = harness();
    h.tracer.lock().on_turn_start("hello");
    h.main_stage_start(Stage::Reason);
    h.main_llm_start(0);
    h.main_llm_end(0, "hello");
    std::thread::sleep(Duration::from_millis(2)); // stage duration > 0（v2 条件上报）
    h.main_stage_end(Stage::Reason, StageStatus::Done);
    h.main_stage_start(Stage::Act);
    h.main_tool_start("call_bash", "Bash");
    h.main_tool_end("call_bash");
    std::thread::sleep(Duration::from_millis(2));
    h.main_stage_end(Stage::Act, StageStatus::Done);
    h.turn_end();
    tokio::task::yield_now().await;

    let events = h.session.events_snapshot();
    let graph = build_graph(&events);
    assert_acyclic(&graph);
    let main_obs = h.tracer.lock().agent_observation_id.clone();

    assert!(
        agent_obs_creates(&events).is_empty(),
        "无 subagent 场景不应产生 AGENT obs"
    );
    let (main_stage, batch_id) = assert_main_structure(&graph, &events, &main_obs);
    // 主 LLM generation：parent = 主 Reason stage span（LLM 发生在 Reason 阶段）
    let main_reason = events
        .iter()
        .filter_map(|e| {
            if let IngestionEvent::SpanCreate { body, .. } = e {
                if body.name.as_deref() == Some("stage-reason")
                    && body.parent_observation_id.as_deref() == Some(main_obs.as_str())
                {
                    return body.id.clone();
                }
            }
            None
        })
        .next()
        .expect("主 stage-reason span 应上报");
    let (gen_id, gen_parent, _, _) =
        generation_by_output(&events, "hello").expect("主 generation 应上报");
    assert_eq!(
        gen_parent.as_deref(),
        Some(main_reason.as_str()),
        "主 LLM 应挂主 stage span"
    );
    assert!(
        chain_reaches_before(&graph, &gen_id, &main_obs, &batch_id),
        "主 LLM 链应最终归 agent-run"
    );
    let _ = main_stage;
    assert_eq!(
        graph.len(),
        6,
        "主结构：agent-run + 2 stage + batch + 工具 + gen"
    );
}

// ── C11：并行双 subagent 交错（双 producer 交替注入） ──────────────────────────

/// 主ToolStart A、主ToolStart B、Start A、Start B、A.StageStart、B.StageStart、
/// A.Llm、B.Tool、A.StageEnd、B.StageEnd、ToolEnded A、ToolEnded B、Stop A、Stop B。
/// 各自内容 parent 指向各自 AGENT obs；无任何 A 内容挂 B；generation 不串。
#[tokio::test]
async fn test_parallel_interleaved_producers() {
    let h = harness();
    let a = child_id(1);
    let b = child_id(2);
    h.main_stage_start(Stage::Act);
    h.main_tool_start("call_a", "Agent");
    h.main_tool_start("call_b", "Agent");
    h.child_start(a, "explorer-a", false);
    h.child_start(b, "explorer-b", false);
    h.child_stage_start(a, Stage::Reason);
    h.child_stage_start(b, Stage::Reason);
    std::thread::sleep(Duration::from_millis(2));
    h.child_llm_start(a, 0);
    h.child_llm_end(a, 0, "a-out");
    h.child_llm_start(b, 0);
    h.child_llm_end(b, 0, "b-out");
    h.child_tool_start(a, "call_a1", "Bash");
    h.child_tool_end(a, "call_a1");
    h.child_tool_start(b, "call_b1", "Grep");
    h.child_tool_end(b, "call_b1");
    h.child_stage_end(a, Stage::Reason, StageStatus::Done);
    h.child_stage_end(b, Stage::Reason, StageStatus::Done);
    h.main_tool_end("call_a");
    h.main_tool_end("call_b");
    h.child_stop(a, "ra");
    h.child_stop(b, "rb");
    h.main_stage_end(Stage::Act, StageStatus::Done);
    h.turn_end();
    tokio::task::yield_now().await;

    let events = h.session.events_snapshot();
    let graph = build_graph(&events);
    assert_acyclic(&graph);
    let main_obs = h.tracer.lock().agent_observation_id.clone();
    let (main_stage, _) = assert_main_structure(&graph, &events, &main_obs);

    // 两个 child 各一个 AGENT obs，parent 均为主 Act stage，id 不同
    let creates = agent_obs_creates(&events);
    assert_eq!(creates.len(), 2, "两个 child 各一个 AGENT obs");
    let obs_a = creates
        .iter()
        .find(|(id, _, _)| {
            h.tracer
                .lock()
                .subagent
                .observation_id_of(&a.to_string())
                .as_deref()
                == Some(id.as_str())
        })
        .expect("A 的 AGENT obs");
    let obs_b = creates
        .iter()
        .find(|(id, _, _)| {
            h.tracer
                .lock()
                .subagent
                .observation_id_of(&b.to_string())
                .as_deref()
                == Some(id.as_str())
        })
        .expect("B 的 AGENT obs");
    assert_ne!(obs_a.0, obs_b.0, "A/B 的 AGENT obs id 应不同");
    for (_, parent, _) in &creates {
        assert_eq!(
            parent.as_deref(),
            Some(main_stage.as_str()),
            "AGENT obs parent 应为主 Act stage（冻结）"
        );
    }

    // 各自 stage 挂各自 AGENT obs（两个 stage-reason span 按 parent 区分）
    let a_stage = events
        .iter()
        .filter_map(|e| {
            if let IngestionEvent::SpanCreate { body, .. } = e {
                if body.name.as_deref() == Some("stage-reason")
                    && body.parent_observation_id.as_deref() == Some(obs_a.0.as_str())
                {
                    return body.id.clone();
                }
            }
            None
        })
        .next()
        .expect("A 的 stage span");
    let b_stage = events
        .iter()
        .filter_map(|e| {
            if let IngestionEvent::SpanCreate { body, .. } = e {
                if body.name.as_deref() == Some("stage-reason")
                    && body.parent_observation_id.as_deref() == Some(obs_b.0.as_str())
                {
                    return body.id.clone();
                }
            }
            None
        })
        .next()
        .expect("B 的 stage span");

    // A/B 的 generation 各自挂各自的 stage
    let (gen_a, gen_a_parent, _, _) = generation_by_output(&events, "a-out").expect("A generation");
    let (gen_b, gen_b_parent, _, _) = generation_by_output(&events, "b-out").expect("B generation");
    assert_eq!(gen_a_parent.as_deref(), Some(a_stage.as_str()));
    assert_eq!(gen_b_parent.as_deref(), Some(b_stage.as_str()));
    assert_ne!(gen_a_parent, gen_b_parent, "A/B generation parent 不得相同");

    // 工具各自 batch：A 的 Bash 与 B 的 Grep 挂不同 batch
    let (bash_id, bash_parent, _, _) = tool_obs_by_name(&events, "Bash").expect("A 的 Bash");
    let (grep_id, grep_parent, _, _) = tool_obs_by_name(&events, "Grep").expect("B 的 Grep");
    let a_batch = events
        .iter()
        .filter_map(|e| {
            if let IngestionEvent::SpanCreate { body, .. } = e {
                if body.name.as_deref() == Some("tool-batch")
                    && body.parent_observation_id.as_deref() == Some(a_stage.as_str())
                {
                    return body.id.clone();
                }
            }
            None
        })
        .next()
        .expect("A 的 tool-batch 应挂 A 的 stage");
    let b_batch = events
        .iter()
        .filter_map(|e| {
            if let IngestionEvent::SpanCreate { body, .. } = e {
                if body.name.as_deref() == Some("tool-batch")
                    && body.parent_observation_id.as_deref() == Some(b_stage.as_str())
                {
                    return body.id.clone();
                }
            }
            None
        })
        .next()
        .expect("B 的 tool-batch 应挂 B 的 stage");
    assert_ne!(bash_parent, grep_parent, "A/B 工具应挂各自 tool-batch");
    assert_eq!(bash_parent.as_deref(), Some(a_batch.as_str()));
    assert_eq!(grep_parent.as_deref(), Some(b_batch.as_str()));

    // 无任何 A 内容挂 B：链检查
    assert!(chain_reaches_before(&graph, &gen_a, &obs_a.0, &obs_b.0));
    assert!(chain_reaches_before(&graph, &bash_id, &obs_a.0, &obs_b.0));
    assert!(chain_reaches_before(&graph, &grep_id, &obs_b.0, &obs_a.0));

    // 各自时间窗包含各自内容
    assert_agent_time_contains(
        &events,
        &obs_a.0,
        &[a_stage.as_str(), gen_a.as_str(), bash_id.as_str()],
    );
    assert_agent_time_contains(&events, &obs_b.0, &[gen_b.as_str(), grep_id.as_str()]);
    // 无任何内容直接挂 agent-run（仅主 stage span）
    assert_eq!(
        graph
            .iter()
            .filter(|(_, p)| p.as_deref() == Some(main_obs.as_str()))
            .count(),
        1
    );
    // 两信号齐备后全部关闭
    assert_eq!(agent_obs_completions(&events).len(), 2);
}

/// provider 未返回 usage 的调用：Langfuse 必须记录「未上报」，不得写一条
/// 0 token 的计费记录。request_id 与 usage 独立，仍须出现在 metadata。
#[test]
fn an_llm_call_without_provider_usage_does_not_bill_zero_tokens() {
    let h = harness();
    h.main_llm_start(0);
    h.b1.process_observe_event(&ObserveEvent::LlmCallEnd {
        attempt_id: h.turn,
        agent_id: h.main,
        step: 0,
        model: "claude-4.7".to_string(),
        output: "no usage".to_string(),
        usage: None,
        request_id: Some("req-no-usage".to_string()),
    });

    let events = h.session.events_snapshot();
    let generation = events
        .iter()
        .find_map(|event| match event {
            IngestionEvent::GenerationCreate { body, .. } => Some(body),
            _ => None,
        })
        .expect("LlmCallEnd must close a generation");
    assert!(
        generation.usage_details.is_none(),
        "缺失 usage 不得写成 0 计费: {:?}",
        generation.usage_details
    );
    assert!(
        generation.usage.is_none(),
        "缺失 usage 不得写 usage 对象: {:?}",
        generation.usage
    );
    assert_eq!(
        generation
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("request_id"))
            .and_then(serde_json::Value::as_str),
        Some("req-no-usage"),
        "request_id 与 usage 独立，必须写入 metadata"
    );
}

#[path = "bridge/compact_interleaving_test.rs"]
mod compact_interleaving;

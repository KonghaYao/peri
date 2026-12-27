//! 会话 frozen 数据的版本化持久化格式。
//!
//! wire blob 由 [`ThreadStore`](peri_acp_types::store::ThreadStore) 专用接口
//! 持久化，不进入 `ThreadMeta` / thread list。未知未来版本 fail closed，禁止
//! 旧二进制以当前格式覆盖。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use peri_agent::session::exec::executor::FrozenSessionData;
use serde::{Deserialize, Serialize};

const FROZEN_SNAPSHOT_VERSION: u64 = 5;
const LAST_RETIRED_PROTOCOL: u8 = 2;

#[derive(Debug, thiserror::Error)]
pub(crate) enum FrozenSnapshotError {
    #[error("invalid frozen snapshot: {0}")]
    Invalid(#[from] serde_json::Error),
    #[error("unsupported frozen snapshot version: {0}")]
    UnsupportedVersion(u64),
    #[error(
        "This session used a retired execution mode. Its history is read-only; start a new session to run work."
    )]
    RetiredExecutionMode,
}

#[derive(Serialize, Deserialize)]
struct FrozenSnapshotEnvelope<T> {
    version: u64,
    data: T,
}

#[derive(Serialize, Deserialize)]
struct FrozenSnapshotV5 {
    enabled_sections: BTreeSet<String>,
    #[serde(flatten)]
    previous: FrozenSnapshotV4,
}

#[derive(Serialize, Deserialize)]
struct FrozenSnapshotV4 {
    #[serde(flatten)]
    previous: FrozenSnapshotV3,
    builtin_assembly_mode: peri_acp_types::builtin_mcp::BuiltinAssemblyMode,
}

#[derive(Serialize, Deserialize)]
struct FrozenSnapshotV3 {
    #[serde(flatten)]
    previous: FrozenSnapshotV2,
    environment_prompt: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct FrozenSnapshotV2 {
    #[serde(flatten)]
    legacy: FrozenSnapshotV1,
    external_instructions: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct FrozenSnapshotV1 {
    system_prompt: String,
    claude_md: String,
    claude_local_md: Option<String>,
    skill_summary: String,
    date: String,
    language: Option<String>,
    meta_harness: MetaHarnessSnapshotV1,
    /// beta flag 冻结值（设计 §消费契约）。V1 的可选加性字段：旧 blob 没有该键 →
    /// 空投影（一切按 false，与 flag 引入前的行为一致），不按当前配置重建
    /// （ARC-FROZEN-001）。
    #[serde(default)]
    beta_flags: BetaFlagsSnapshotV1,
    // Read-only discriminator from historical snapshots. New snapshots omit it.
    #[serde(default, skip_serializing)]
    board_protocol: Option<u8>,
    /// 冻结运行环境（H3）。V1 的可选加性字段：旧 blob 没有该键 → `None`
    /// （unavailable，不重探本地值冒充）；新 blob 写入结构化环境快照。
    #[serde(default)]
    runtime_env: Option<peri_acp_types::frozen::FrozenRuntimeEnv>,
}

#[derive(Serialize, Deserialize)]
struct MetaHarnessSnapshotV1 {
    section_overrides: BTreeMap<String, String>,
    disabled_middlewares: BTreeSet<String>,
    built_in_subagents_enabled: bool,
    /// V1 可选加性字段：旧 blob 缺键 → `true`（开关引入前的行为 = 自动标题开启）。
    #[serde(default = "default_true")]
    session_title_enabled: bool,
    /// V1 可选加性字段：旧 blob 缺键 → `true`（开关引入前的行为 = 预测开启）。
    #[serde(default = "default_true")]
    prediction_enabled: bool,
}

fn default_true() -> bool {
    true
}

/// beta flag 冻结值的持久化形状（与 `BetaFlags` 同构；只存已覆盖条目）。
#[derive(Serialize, Deserialize, Default)]
struct BetaFlagsSnapshotV1 {
    overrides: BTreeMap<String, BetaFlagValueSnapshotV1>,
}

#[derive(Serialize, Deserialize)]
struct BetaFlagValueSnapshotV1 {
    enabled: bool,
    origin: BetaFlagOriginSnapshotV1,
}

#[derive(Serialize, Deserialize)]
enum BetaFlagOriginSnapshotV1 {
    Global,
    Workspace,
}

pub(crate) fn encode_frozen_snapshot(
    frozen: &FrozenSessionData,
) -> Result<String, FrozenSnapshotError> {
    let meta = frozen.meta_harness();
    let data = FrozenSnapshotV1 {
        system_prompt: frozen.system_prompt().to_string(),
        claude_md: frozen.claude_md().unwrap_or_default().to_string(),
        claude_local_md: frozen.claude_local_md().map(str::to_string),
        skill_summary: frozen.skill_summary().unwrap_or_default().to_string(),
        date: frozen.date().to_string(),
        language: frozen.language().map(str::to_string),
        meta_harness: MetaHarnessSnapshotV1 {
            section_overrides: meta
                .section_overrides
                .iter()
                .map(|(key, value)| (key.clone(), value.to_string()))
                .collect(),
            disabled_middlewares: meta.disabled_middlewares.iter().cloned().collect(),
            built_in_subagents_enabled: meta.built_in_subagents_enabled,
            session_title_enabled: meta.session_title_enabled,
            prediction_enabled: meta.prediction_enabled,
        },
        board_protocol: None,
        beta_flags: BetaFlagsSnapshotV1 {
            overrides: frozen
                .v2_frozen()
                .beta_flags
                .overrides()
                .map(|(id, value)| {
                    (
                        id.to_string(),
                        BetaFlagValueSnapshotV1 {
                            enabled: value.enabled,
                            origin: match value.origin {
                                peri_acp_types::beta_flags::BetaFlagOrigin::Global => {
                                    BetaFlagOriginSnapshotV1::Global
                                }
                                peri_acp_types::beta_flags::BetaFlagOrigin::Workspace => {
                                    BetaFlagOriginSnapshotV1::Workspace
                                }
                            },
                        },
                    )
                })
                .collect(),
        },
        runtime_env: frozen.runtime_env().cloned(),
    };
    if frozen.v2_frozen().legacy_embedded_instructions {
        // Keep the old provenance intact. V2 null would incorrectly claim that this
        // prompt has no external extension and permit unsafe derivative rendering.
        serde_json::to_string(&FrozenSnapshotEnvelope { version: 1, data })
            .map_err(FrozenSnapshotError::Invalid)
    } else if frozen.v2_frozen().legacy_embedded_environment {
        // Keep legacy provenance when re-saving a main session. A prepared
        // derived environment must not be appended to its unchanged main prompt.
        serde_json::to_string(&FrozenSnapshotEnvelope {
            version: 2,
            data: FrozenSnapshotV2 {
                legacy: data,
                external_instructions: frozen
                    .v2_frozen()
                    .external_instructions
                    .as_deref()
                    .map(str::to_owned),
            },
        })
        .map_err(FrozenSnapshotError::Invalid)
    } else {
        let enabled_sections: BTreeSet<String> = meta
            .enabled_sections
            .iter()
            .chain(meta.section_overrides.keys())
            .cloned()
            .collect();
        validate_enabled_sections(&enabled_sections)?;
        serde_json::to_string(&FrozenSnapshotEnvelope {
            version: FROZEN_SNAPSHOT_VERSION,
            data: FrozenSnapshotV5 {
                enabled_sections,
                previous: FrozenSnapshotV4 {
                    previous: FrozenSnapshotV3 {
                        previous: FrozenSnapshotV2 {
                            legacy: data,
                            external_instructions: frozen
                                .v2_frozen()
                                .external_instructions
                                .as_deref()
                                .map(str::to_owned),
                        },
                        environment_prompt: frozen
                            .v2_frozen()
                            .environment_prompt
                            .as_deref()
                            .map(str::to_owned),
                    },
                    builtin_assembly_mode: frozen.v2_frozen().builtin_assembly_mode,
                },
            },
        })
        .map_err(FrozenSnapshotError::Invalid)
    }
}

pub(crate) fn decode_frozen_snapshot(raw: &str) -> Result<FrozenSessionData, FrozenSnapshotError> {
    let value: serde_json::Value = serde_json::from_str(raw)?;
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| invalid_snapshot("missing unsigned version"))?;
    let mut enabled_sections = None;
    if version == 5 {
        validate_v5_required_fields(&value)?;
        let sections =
            serde_json::from_value::<HashSet<String>>(value["data"]["enabled_sections"].clone())?;
        validate_enabled_sections(&sections)?;
        enabled_sections = Some(sections);
    }
    let (data, external_instructions, legacy_embedded_instructions, environment_prompt, mode) =
        match version {
            1 => {
                let envelope: FrozenSnapshotEnvelope<FrozenSnapshotV1> =
                    serde_json::from_value(value)?;
                let legacy = envelope.data.system_prompt.contains("<agent_instructions>");
                (
                    envelope.data,
                    None,
                    legacy,
                    None,
                    peri_acp_types::builtin_mcp::BuiltinAssemblyMode::LegacyInstances,
                )
            }
            2..=5 => {
                if value
                    .get("data")
                    .and_then(|data| data.get("external_instructions"))
                    .is_none()
                {
                    return Err(invalid_snapshot("missing external_instructions in V2/V3"));
                }
                let (data, environment_prompt, mode) = if version >= 3 {
                    if value
                        .get("data")
                        .and_then(|data| data.get("environment_prompt"))
                        .is_none()
                    {
                        return Err(invalid_snapshot("missing environment_prompt in V3"));
                    }
                    let (previous, mode) = if version >= 4 {
                        if value
                            .get("data")
                            .and_then(|data| data.get("builtin_assembly_mode"))
                            .is_none()
                        {
                            return Err(invalid_snapshot("missing builtin_assembly_mode in V4"));
                        }
                        let envelope: FrozenSnapshotEnvelope<FrozenSnapshotV4> =
                            serde_json::from_value(value)?;
                        (envelope.data.previous, envelope.data.builtin_assembly_mode)
                    } else {
                        let envelope: FrozenSnapshotEnvelope<FrozenSnapshotV3> =
                            serde_json::from_value(value)?;
                        (
                            envelope.data,
                            peri_acp_types::builtin_mcp::BuiltinAssemblyMode::LegacyInstances,
                        )
                    };
                    let environment = previous.environment_prompt;
                    if environment.as_deref().is_some_and(|body| {
                        body.contains(
                            peri_agent::agent::model_bridge::SYSTEM_PROMPT_DYNAMIC_BOUNDARY,
                        )
                    }) {
                        return Err(invalid_snapshot("invalid environment_prompt in V3"));
                    }
                    (previous.previous, environment.map(Arc::from), mode)
                } else {
                    let envelope: FrozenSnapshotEnvelope<FrozenSnapshotV2> =
                        serde_json::from_value(value)?;
                    (
                        envelope.data,
                        None,
                        peri_acp_types::builtin_mcp::BuiltinAssemblyMode::LegacyInstances,
                    )
                };
                if data.external_instructions.as_deref().is_some_and(|text| {
                    text.len() > 64 * 1024
                        || text.contains(
                            peri_agent::agent::model_bridge::SYSTEM_PROMPT_DYNAMIC_BOUNDARY,
                        )
                }) {
                    return Err(invalid_snapshot("invalid external_instructions in V2/V3"));
                }
                (
                    data.legacy,
                    data.external_instructions
                        .filter(|text| !text.is_empty())
                        .map(Arc::from),
                    false,
                    environment_prompt,
                    mode,
                )
            }
            _ => return Err(FrozenSnapshotError::UnsupportedVersion(version)),
        };
    let enabled_sections = enabled_sections.unwrap_or_else(|| {
        data.meta_harness
            .section_overrides
            .keys()
            .cloned()
            .collect()
    });
    if !data
        .meta_harness
        .section_overrides
        .keys()
        .all(|id| enabled_sections.contains(id))
    {
        return Err(invalid_snapshot("override outside enabled sections"));
    }
    let mut meta_harness = peri_acp_types::meta_harness::MetaHarnessState {
        enabled_sections,
        section_overrides: data
            .meta_harness
            .section_overrides
            .into_iter()
            .map(|(key, value)| (key, Arc::<str>::from(value)))
            .collect::<HashMap<_, _>>(),
        disabled_middlewares: data
            .meta_harness
            .disabled_middlewares
            .into_iter()
            .collect::<HashSet<_>>(),
        built_in_subagents_enabled: data.meta_harness.built_in_subagents_enabled,
        session_title_enabled: data.meta_harness.session_title_enabled,
        prediction_enabled: data.meta_harness.prediction_enabled,
    };
    let mut flags = data.beta_flags.overrides;
    let legacy_mode = flags.remove("kanban-v1").is_some_and(|flag| flag.enabled);
    let coordinator = flags
        .remove("coordinator-v1")
        .is_some_and(|flag| flag.enabled);
    // The final writer recorded the protocol even when deployment or user policy
    // had closed this mode. Earlier/unknown protocol revisions cannot be resumed.
    let disabled = &mut meta_harness.disabled_middlewares;
    let closed = disabled.contains("CoordinatorMiddleware")
        || disabled.contains("board")
        || disabled.contains(peri_acp_types::meta_harness::ChainSlot::Mcp.name())
        || disabled.contains(peri_acp_types::meta_harness::ChainSlot::ToolSearch.name())
        || peri_acp_types::builtin_mcp::closed_capability_names(
            disabled.iter().map(String::as_str),
        )
        .contains("workspace");
    if legacy_mode
        || (coordinator && (data.board_protocol != Some(LAST_RETIRED_PROTOCOL) || !closed))
    {
        return Err(FrozenSnapshotError::RetiredExecutionMode);
    }
    disabled.remove("board");
    disabled.remove("CoordinatorMiddleware");
    let beta_flags =
        peri_acp_types::beta_flags::BetaFlags::from_values(flags.into_iter().map(|(id, value)| {
            (
                id,
                peri_acp_types::beta_flags::BetaFlagValue {
                    enabled: value.enabled,
                    origin: match value.origin {
                        BetaFlagOriginSnapshotV1::Global => {
                            peri_acp_types::beta_flags::BetaFlagOrigin::Global
                        }
                        BetaFlagOriginSnapshotV1::Workspace => {
                            peri_acp_types::beta_flags::BetaFlagOrigin::Workspace
                        }
                    },
                },
            )
        }));
    // D5：旧快照的覆盖总预算只诊断、不改写（返回值与正文逐字保持）。
    crate::prompt::section_validation::log_override_budget_audit(&meta_harness);
    let frozen = peri_agent::session::FrozenContext {
        system_prompt: Arc::from(data.system_prompt),
        external_instructions,
        environment_prompt,
        legacy_embedded_environment: version < 3,
        legacy_embedded_instructions,
        claude_md: Arc::from(data.claude_md),
        skill_summary: Arc::from(data.skill_summary),
        date: Arc::from(data.date),
        language: data.language.map(Arc::from),
        meta_harness,
        // 旧 blob 缺该键（`#[serde(default)]`）→ 空投影：历史会话保持「全部按 false」，
        // 不按当前配置重建。
        beta_flags,
        builtin_assembly_mode: mode,
        // 旧 blob 缺该键（`#[serde(default)]`）→ None = unavailable；不重探
        // 本地环境冒充历史快照（H3 旧数据策略）。
        runtime_env: data.runtime_env,
    };
    Ok(FrozenSessionData::from_frozen_parts(
        frozen,
        data.claude_local_md.map(Arc::from),
    ))
}

/// V5 `enabled_sections` 只允许声明已知段落；未知键 fail closed。
fn validate_enabled_sections<'a>(
    sections: impl IntoIterator<Item = &'a String>,
) -> Result<(), FrozenSnapshotError> {
    if let Some(unknown) = sections
        .into_iter()
        .find(|id| !peri_acp_types::meta_harness::SECTION_IDS.contains(&id.as_str()))
    {
        return Err(invalid_snapshot(&format!(
            "unknown enabled section: {unknown}"
        )));
    }
    Ok(())
}

/// 宿主对 Agent 层暴露的持久化快照解码端口实现。
pub(crate) struct AcpFrozenSnapshotDecoder;

impl peri_agent::session::subagent::FrozenSnapshotDecoder for AcpFrozenSnapshotDecoder {
    fn decode(&self, raw: &str) -> Result<FrozenSessionData, String> {
        decode_frozen_snapshot(raw).map_err(|error| error.to_string())
    }
}

/// V5 是当前写入的完整格式；缺任一固定字段都视为损坏并 fail closed。
fn validate_v5_required_fields(value: &serde_json::Value) -> Result<(), FrozenSnapshotError> {
    let data = value
        .get("data")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| invalid_snapshot("missing V5 data object"))?;
    for key in [
        "system_prompt",
        "claude_md",
        "claude_local_md",
        "skill_summary",
        "date",
        "language",
        "meta_harness",
        "beta_flags",
        "runtime_env",
        "external_instructions",
        "environment_prompt",
        "builtin_assembly_mode",
        "enabled_sections",
    ] {
        if data.get(key).is_none() {
            return Err(invalid_snapshot("missing V5 field"));
        }
    }
    let harness = data
        .get("meta_harness")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| invalid_snapshot("missing V5 meta_harness object"))?;
    for key in [
        "section_overrides",
        "disabled_middlewares",
        "built_in_subagents_enabled",
        "session_title_enabled",
        "prediction_enabled",
    ] {
        if harness.get(key).is_none() {
            return Err(invalid_snapshot("missing V5 policy"));
        }
    }
    Ok(())
}

fn invalid_snapshot(message: &str) -> FrozenSnapshotError {
    FrozenSnapshotError::Invalid(<serde_json::Error as serde::de::Error>::custom(message))
}

#[cfg(test)]
#[path = "frozen_snapshot_test.rs"]
mod tests;

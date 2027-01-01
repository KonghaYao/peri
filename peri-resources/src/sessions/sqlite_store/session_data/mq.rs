//! Thread MQ 的本机 SQLite 行为：入队、投影查询、取消、原子移交与清理。
//!
//! 写路径只有一种形状：`BEGIN IMMEDIATE` … `COMMIT`，读判定与写入在同一事务里，提交成功才
//! 返回「已接纳 / 已移交」。这不是实现细节——「先写历史再删 MQ」或反过来都会留下半移交，
//! 而 `docs/design/14-thread-mq.md`「Receive 与关闭」要求数据库负责全有或全无。
//!
//! 判定顺序固定为「历史 → MQ → 插入」：历史事实优先于 MQ 事实（已移交的 ID 不会再入队），
//! 条件插入再挡一次与 Receive 的并发。

use super::{
    MessageId, SessionResourceResult, SqliteConnection, SqliteSessionData,
    TerminalSettlementOutcome, ThreadId,
};
use crate::sessions::sqlite_store::session_data::refresh_history_derivations;

use crate::sessions::mq_rows::RawMqHeader;
use crate::sessions::mq_rows::RawMqRow;
use crate::sessions::mq_rows::DELETE_THREAD_MQ_ROW_SQL;
use crate::sessions::mq_rows::INSERT_MESSAGE_SQL;
use crate::sessions::mq_rows::INSERT_THREAD_MQ_SQL;
use crate::sessions::mq_rows::SELECT_MESSAGE_ROW_SQL;
use crate::sessions::mq_rows::SELECT_THREAD_MQ_BY_ID_SQL;
use crate::sessions::mq_rows::SELECT_THREAD_MQ_POLICIES_SQL;
use peri_acp_types::session::{
    MessageSource, MqCancelOutcome, MqEnqueueDisposition, MqEnqueueOutcome, MqEntry, MqFilter,
    MqHeader, MqInput, MqReceiveDisposition, MqReceiveItem, MqReceiveItemOutcome, MqReceiveOutcome,
    MqReceiveSelection, MqReceiveStatus, MqWatermark,
};

use super::mq_payload::{
    entry_of, filtered_mq_select, listed_entry_of, MqHeaderRow, MqListRow, MqRow,
};

/// 结算批内的结果接纳：与 [`INSERT_THREAD_MQ_SQL`] 同列同条件，额外要求 child 仍 `active`。
///
/// 0 行同时表示「结果 ID 已落地」「child 已终态」或「结果 ID 属于别的 thread」，
/// 调用方按既有事实归类，不能把 0 行当成成功写入。
const INSERT_TERMINAL_RESULT_MQ_SQL: &str = "INSERT INTO thread_mq
    (thread_id, id, enqueued_at, kind, source, policy_json, payload_json, original_draft)
    SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8
    WHERE NOT EXISTS (SELECT 1 FROM messages WHERE message_id = ?2)
      AND NOT EXISTS (SELECT 1 FROM thread_mq WHERE id = ?2)
      AND EXISTS (SELECT 1 FROM threads WHERE id = ?1)
      AND EXISTS (SELECT 1 FROM threads WHERE id = ?9 AND agent_status = 'active')";

/// 结算批内的接收方提升：只认本次结果在目标 MQ 里的待发行，且 target 与 child 都仍
/// `active`。终态 target 的 `work_state` 是派生值，提升会把它改回 `working`。
///
/// 结果投递回 child 自己时由调用方跳过，避免把刚写的终态重新提升为 `working`。
const PROMOTE_RECEIVER_ON_TERMINAL_SQL: &str = "UPDATE threads SET work_state = 'working'
    WHERE id = ?1 AND work_state IN ('idle', 'stopped') AND agent_status = 'active'
      AND EXISTS (SELECT 1 FROM thread_mq WHERE thread_id = ?1 AND id = ?2)
      AND EXISTS (SELECT 1 FROM threads WHERE id = ?3 AND agent_status = 'active')";

/// 终态 + 工作意图一次写入；`agent_status = 'active'` 保证同一 child 的终态只写一次。
const SETTLE_CHILD_TERMINAL_SQL: &str = "UPDATE threads
    SET agent_status = ?1, updated_at = ?2, work_state = ?3
    WHERE id = ?4 AND agent_status = 'active'";

impl SqliteSessionData {
    pub(super) async fn enqueue_mq(
        &self,
        thread_id: &ThreadId,
        input: MqInput,
    ) -> SessionResourceResult<MqEnqueueOutcome> {
        self.writable()?;
        // MQ 与最终 own history 必须用同一个稳定 ID：载荷自带别的 id 会让「删除 MQ 行」
        // 与「历史里那一条」指向两个身份，移交后既查不回也去重不了。
        if input.payload.id() != input.id {
            return Err(super::invalid_input(
                "MQ payload id must match the queued message id",
            ));
        }
        let payload =
            crate::sessions::mq_rows::payload_json(&input.payload, &input.plugin_selections)?;
        let policy = crate::sessions::mq_rows::policy_json(&input.policy);
        let kind = crate::sessions::mq_rows::kind_token(input.kind)?;
        let source = crate::sessions::mq_rows::source_token(&input.source)?;
        let ensures_processing = crate::sessions::mq_rows::grants_work(&input);
        let message_id = input.id.as_uuid().to_string();
        let incoming = RawMqRow {
            id: &message_id,
            enqueued_at: "",
            kind: &kind,
            source: &source,
            policy_json: &policy,
            payload_json: &payload,
            original_draft: input.original_draft.as_deref(),
        };
        let mut tx = self
            .database
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        self.require_session(&mut tx, thread_id).await?;
        // 「历史 → MQ → 条件插入」一次走完：条件插入 0 行只可能来自并发 Receive 抢先
        // （本机写入由 `BEGIN IMMEDIATE` 串行化，跨进程的竞争者也被同一把锁挡住）。
        // 这时不重试出新行，而是回到事实判定。
        if let Some(outcome) = self.mq_enqueue_fact(&mut tx, thread_id, &incoming).await? {
            // 重投只核对旧事实，不再授予运行资格。
            tx.commit()
                .await
                .map_err(|_| super::commit_failure(Some(thread_id.clone())))?;
            return Ok(outcome);
        }
        let enqueued_at = crate::sessions::mq_rows::enqueued_at_now();
        let inserted = sqlx::query(INSERT_THREAD_MQ_SQL)
            .bind(thread_id.as_str())
            .bind(incoming.id)
            .bind(&enqueued_at)
            .bind(incoming.kind)
            .bind(incoming.source)
            .bind(incoming.policy_json)
            .bind(incoming.payload_json)
            .bind(incoming.original_draft)
            .execute(&mut *tx)
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        let outcome = if inserted.rows_affected() == 1 {
            MqEnqueueOutcome {
                disposition: MqEnqueueDisposition::Inserted,
                entry: crate::sessions::mq_rows::decode_entry(RawMqRow {
                    enqueued_at: &enqueued_at,
                    ..incoming
                })?,
            }
        } else {
            // 判定的三条事实在插入时都不成立、插入又没落行：只能是对手在两次语句之间提交了
            // 同 ID。如实报告冲突，由调用方按稳定 ID 重读，不制造第二行。
            return Err(crate::sessions::failure::conflict(
                "MQ enqueue raced the same message id; read the id back before retrying",
            ));
        };
        self.maintain_work_intent_on_accept(&mut tx, thread_id, ensures_processing)
            .await?;
        tx.commit()
            .await
            .map_err(|_| super::commit_failure(Some(thread_id.clone())))?;
        Ok(outcome)
    }

    /// 首次接纳授予独立资格，终态 thread 仍需显式恢复。
    async fn maintain_work_intent_on_accept(
        &self,
        connection: &mut SqliteConnection,
        thread_id: &ThreadId,
        ensures_processing: bool,
    ) -> SessionResourceResult<()> {
        if !ensures_processing {
            return Ok(());
        }
        sqlx::query(
            "UPDATE threads SET work_state = 'working'
             WHERE id = ?1 AND work_state IN ('idle', 'stopped') AND agent_status = 'active'",
        )
        .bind(thread_id.as_str())
        .execute(&mut *connection)
        .await
        .map_err(|error| super::map_sqlx(&error))?;
        Ok(())
    }

    pub(super) async fn stop_work_for_inputs_mq(
        &self,
        thread_id: &ThreadId,
        inputs: &[MessageId],
    ) -> SessionResourceResult<()> {
        self.writable()?;
        let mut tx = self
            .database
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        self.require_session(&mut tx, thread_id).await?;
        let state = if pending_ensures_processing(&mut tx, thread_id, inputs).await? {
            "working"
        } else {
            "stopped"
        };
        sqlx::query("UPDATE threads SET work_state = ?1 WHERE id = ?2 AND agent_status = 'active'")
            .bind(state)
            .bind(thread_id.as_str())
            .execute(&mut *tx)
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        tx.commit()
            .await
            .map_err(|_| super::commit_failure(Some(thread_id.clone())))
    }

    /// turn 收尾：没有待处理的 `EnsureProcessing` 条目才把 `working` 收敛为 `idle`。
    ///
    /// 判定与写入在同一次 `BEGIN IMMEDIATE` 内，避免覆盖刚到的消息；`stopped` 不在
    /// 条件里，收尾不能解除显式停止（设计 §5.1）。返回是否真的写入。
    pub(super) async fn settle_work_state_after_turn_mq(
        &self,
        thread_id: &ThreadId,
    ) -> SessionResourceResult<bool> {
        self.writable()?;
        let mut tx = self
            .database
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        self.require_session(&mut tx, thread_id).await?;
        if pending_ensures_processing(&mut tx, thread_id, &[]).await? {
            tx.commit()
                .await
                .map_err(|_| super::commit_failure(Some(thread_id.clone())))?;
            return Ok(false);
        }
        let updated = sqlx::query(
            "UPDATE threads SET work_state = 'idle' WHERE id = ?1 AND work_state = 'working'",
        )
        .bind(thread_id.as_str())
        .execute(&mut *tx)
        .await
        .map_err(|error| super::map_sqlx(&error))?;
        tx.commit()
            .await
            .map_err(|_| super::commit_failure(Some(thread_id.clone())))?;
        Ok(updated.rows_affected() == 1)
    }

    /// 入队的事实判定：已经成立的「同 ID」事实优先于本次插入。
    ///
    /// 返回 `None` 表示没有既有事实，调用方继续尝试条件插入。
    async fn mq_enqueue_fact(
        &self,
        connection: &mut SqliteConnection,
        thread_id: &ThreadId,
        incoming: &RawMqRow<'_>,
    ) -> SessionResourceResult<Option<MqEnqueueOutcome>> {
        if let Some((owner, content)) = message_fact(connection, incoming.id).await? {
            if owner != thread_id.as_str() {
                return Err(crate::sessions::failure::conflict(
                    "message id already belongs to another thread's history",
                ));
            }
            // 用户 prompt 的稳定 ID 由幂等键派生：只有正文一致才是同一次提交的重试。
            // 其它来源沿用「已移交即忽略」的既有语义。
            if crate::sessions::mq_rows::same_id_requires_same_content_tokens(
                incoming.kind,
                incoming.source,
            ) && !crate::sessions::mq_rows::same_payload(&content, incoming.payload_json)
            {
                return Err(crate::sessions::failure::conflict(
                    "a different message already uses this id in the thread history",
                ));
            }
            return Ok(Some(MqEnqueueOutcome {
                disposition: MqEnqueueDisposition::AlreadyHandedOff,
                // 历史行不保存入队时间，也没有 MQ 行：这里回的是请求内容的投影。
                entry: crate::sessions::mq_rows::decode_entry(RawMqRow {
                    enqueued_at: &crate::sessions::mq_rows::enqueued_at_now(),
                    ..*incoming
                })?,
            }));
        }
        let Some(row) = mq_row_by_id(connection, incoming.id).await? else {
            return Ok(None);
        };
        if row.0 != thread_id.as_str() {
            return Err(crate::sessions::failure::conflict(
                "message id already belongs to another thread",
            ));
        }
        // 逐列比对**已序列化的形态**：两边的 token 由同一份序列化派生，文本相等即值相等。
        // 仅 prompt+user_input 要求正文全等；其它来源复用旧 ID 时保留既有待发行。
        let strict = crate::sessions::mq_rows::same_id_requires_same_content_tokens(
            incoming.kind,
            incoming.source,
        );
        let same = row.3 == incoming.kind
            && row.4 == incoming.source
            && row.5 == incoming.policy_json
            && (!strict || crate::sessions::mq_rows::same_payload(&row.6, incoming.payload_json))
            && row.7.as_deref() == incoming.original_draft;
        if !same {
            return Err(crate::sessions::failure::conflict(
                "a different message already uses this id in the thread MQ",
            ));
        }
        Ok(Some(MqEnqueueOutcome {
            disposition: MqEnqueueDisposition::Existing,
            entry: entry_of(&row)?,
        }))
    }

    pub(super) async fn query_mq(
        &self,
        thread_id: &ThreadId,
        filter: MqFilter,
    ) -> SessionResourceResult<Vec<MqEntry>> {
        let (sql, binds) = filtered_mq_select(
            "id, enqueued_at, kind, source, policy_json, payload_json, original_draft",
            &filter,
        )?;
        let mut query = sqlx::query_as::<_, MqListRow>(sqlx::AssertSqlSafe(sql));
        query = query.bind(thread_id.as_str());
        for bind in binds {
            query = query.bind(bind);
        }
        let rows = query
            .fetch_all(&self.database.pool)
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        rows.iter().map(listed_entry_of).collect()
    }

    /// 控制面投影：只读 id/时间/来源/策略列，不接触正文。
    pub(super) async fn query_mq_headers(
        &self,
        thread_id: &ThreadId,
        filter: MqFilter,
    ) -> SessionResourceResult<Vec<MqHeader>> {
        let (sql, binds) =
            filtered_mq_select("id, enqueued_at, kind, source, policy_json", &filter)?;
        let mut query = sqlx::query_as::<_, MqHeaderRow>(sqlx::AssertSqlSafe(sql));
        query = query.bind(thread_id.as_str());
        for bind in binds {
            query = query.bind(bind);
        }
        let rows = query
            .fetch_all(&self.database.pool)
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        rows.iter()
            .map(|row| {
                crate::sessions::mq_rows::decode_header(RawMqHeader {
                    id: &row.0,
                    enqueued_at: &row.1,
                    kind: &row.2,
                    source: &row.3,
                    policy_json: &row.4,
                })
            })
            .collect()
    }

    /// 行数：`COUNT(*)` 不读正文。
    pub(super) async fn count_mq(&self, thread_id: &ThreadId) -> SessionResourceResult<usize> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM thread_mq WHERE thread_id = ?1")
            .bind(thread_id.as_str())
            .fetch_one(&self.database.pool)
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        usize::try_from(count)
            .map_err(|_| crate::sessions::failure::corrupt("thread MQ count is not representable"))
    }

    /// 存在性：SQL `EXISTS`，不读正文也不计数。
    pub(super) async fn exists_mq(&self, thread_id: &ThreadId) -> SessionResourceResult<bool> {
        let exists: i64 =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM thread_mq WHERE thread_id = ?1)")
                .bind(thread_id.as_str())
                .fetch_one(&self.database.pool)
                .await
                .map_err(|error| super::map_sqlx(&error))?;
        Ok(exists != 0)
    }

    /// 最大水位：只读 `(enqueued_at, id)` 两列并取一条。
    pub(super) async fn watermark_mq(
        &self,
        thread_id: &ThreadId,
    ) -> SessionResourceResult<Option<MqWatermark>> {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT enqueued_at, id FROM thread_mq WHERE thread_id = ?1
             ORDER BY enqueued_at DESC, id DESC LIMIT 1",
        )
        .bind(thread_id.as_str())
        .fetch_optional(&self.database.pool)
        .await
        .map_err(|error| super::map_sqlx(&error))?;
        row.map(|(enqueued_at, id)| {
            let id = id
                .parse::<uuid::Uuid>()
                .map(peri_acp_types::messages::MessageId::from)
                .map_err(|_| {
                    crate::sessions::failure::corrupt("MQ row has an invalid message id")
                })?;
            Ok(MqWatermark { enqueued_at, id })
        })
        .transpose()
    }

    pub(super) async fn cancel_mq(
        &self,
        thread_id: &ThreadId,
        id: MessageId,
    ) -> SessionResourceResult<MqCancelOutcome> {
        self.writable()?;
        let message_id = id.as_uuid().to_string();
        let mut tx = self
            .database
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        self.require_session(&mut tx, thread_id).await?;
        let Some(row) = mq_row_by_id(&mut tx, &message_id).await? else {
            // 没有 MQ 行时只有两种事实：已在历史（并发 Receive 已提交）或当前不存在。
            let status = match message_fact(&mut tx, &message_id).await? {
                Some((owner, _)) if owner == thread_id.as_str() => {
                    MqCancelOutcome::AlreadyHandedOff
                }
                _ => MqCancelOutcome::NotFound,
            };
            tx.commit()
                .await
                .map_err(|_| super::commit_failure(Some(thread_id.clone())))?;
            return Ok(status);
        };
        if row.0 != thread_id.as_str() {
            tx.commit()
                .await
                .map_err(|_| super::commit_failure(Some(thread_id.clone())))?;
            return Ok(MqCancelOutcome::NotFound);
        }
        let entry = entry_of(&row)?;
        if entry.source != MessageSource::UserInput {
            return Err(super::invalid_input(
                "only pending user input can be cancelled from the thread MQ",
            ));
        }
        // 删除条件带 `enqueued_at`：同 ID 被取消后重新入队的行不会被这次操作误删。
        let deleted = sqlx::query(DELETE_THREAD_MQ_ROW_SQL)
            .bind(thread_id.as_str())
            .bind(&message_id)
            .bind(&entry.enqueued_at)
            .execute(&mut *tx)
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        let outcome = if deleted.rows_affected() == 1 {
            MqCancelOutcome::Cancelled(entry)
        } else {
            MqCancelOutcome::NotFound
        };
        tx.commit()
            .await
            .map_err(|_| super::commit_failure(Some(thread_id.clone())))?;
        Ok(outcome)
    }

    pub(super) async fn receive_mq(
        &self,
        thread_id: &ThreadId,
        selection: MqReceiveSelection,
    ) -> SessionResourceResult<MqReceiveOutcome> {
        self.writable()?;
        let mut tx = self
            .database
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        self.require_session(&mut tx, thread_id).await?;
        let mut items = Vec::with_capacity(selection.items.len());
        let mut inserted = false;
        for item in &selection.items {
            items.push(
                self.receive_item(&mut tx, thread_id, item, &mut inserted)
                    .await?,
            );
        }
        if inserted {
            // 计数与更新时间是历史的派生事实：与本次写入同一事务，热态与冷恢复不会分叉。
            refresh_history_derivations(&mut tx, thread_id).await?;
        }
        tx.commit()
            .await
            .map_err(|_| super::commit_failure(Some(thread_id.clone())))?;
        Ok(MqReceiveOutcome { items })
    }

    async fn receive_item(
        &self,
        connection: &mut SqliteConnection,
        thread_id: &ThreadId,
        item: &MqReceiveItem,
        inserted: &mut bool,
    ) -> SessionResourceResult<MqReceiveItemOutcome> {
        let message_id = item.entry.id.as_uuid().to_string();
        let Some(row) = mq_row_by_id(&mut *connection, &message_id).await? else {
            return Ok(crate::sessions::mq_rows::item_outcome(
                item.entry.id,
                MqReceiveStatus::Missing,
                None,
            ));
        };
        let entry = entry_of(&row)?;
        if row.0 != thread_id.as_str()
            || !crate::sessions::mq_rows::is_same_watermark(&entry, &item.entry.watermark())
        {
            // 选择基于旧快照：行已被取消/移交，或同 ID 重新入队。什么都不写。
            return Ok(crate::sessions::mq_rows::item_outcome(
                item.entry.id,
                MqReceiveStatus::Missing,
                None,
            ));
        }
        let status = match item.disposition {
            MqReceiveDisposition::Suppress => MqReceiveStatus::Suppressed,
            MqReceiveDisposition::Commit => {
                match message_fact(&mut *connection, &message_id).await? {
                    Some((owner, content)) => {
                        if owner == thread_id.as_str()
                            && (!crate::sessions::mq_rows::same_id_requires_same_content(
                                entry.kind,
                                &entry.source,
                            ) || crate::sessions::mq_rows::same_payload(
                                &content,
                                &crate::sessions::mq_rows::payload_json(
                                    &entry.payload,
                                    &entry.plugin_selections,
                                )?,
                            ))
                        {
                            MqReceiveStatus::AlreadyPresent
                        } else {
                            // 身份冲突：删掉待发副本，但绝不把这次内容写进历史。
                            MqReceiveStatus::Conflict
                        }
                    }
                    None => {
                        let written = sqlx::query(INSERT_MESSAGE_SQL)
                            .bind(&message_id)
                            .bind(thread_id.as_str())
                            .bind(crate::sessions::canonical::payload_role(&entry.payload))
                            .bind(crate::sessions::mq_rows::payload_json(
                                &entry.payload,
                                &entry.plugin_selections,
                            )?)
                            .execute(&mut *connection)
                            .await
                            .map_err(|error| super::map_sqlx(&error))?;
                        if written.rows_affected() == 1 {
                            *inserted = true;
                            MqReceiveStatus::Committed
                        } else {
                            MqReceiveStatus::Conflict
                        }
                    }
                }
            }
        };
        let deleted = sqlx::query(DELETE_THREAD_MQ_ROW_SQL)
            .bind(thread_id.as_str())
            .bind(&message_id)
            .bind(&entry.enqueued_at)
            .execute(&mut *connection)
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        if deleted.rows_affected() != 1 {
            // `BEGIN IMMEDIATE` 下读到的行不可能在事务内被别的写者删掉。真的发生 0 行时，
            // Commit 历史已经写入，不能再报 Missing 让调用方重试；Suppress 没有写入，按缺失。
            return Ok(crate::sessions::mq_rows::item_outcome(
                item.entry.id,
                if status == MqReceiveStatus::Suppressed {
                    MqReceiveStatus::Missing
                } else {
                    status
                },
                if status == MqReceiveStatus::Suppressed {
                    None
                } else {
                    Some(entry)
                },
            ));
        }
        Ok(crate::sessions::mq_rows::item_outcome(
            item.entry.id,
            status,
            Some(entry),
        ))
    }

    /// 本地 child 终态结算：终态、工作意图与结果接纳共用一次 `BEGIN IMMEDIATE`。
    ///
    /// 三步分开提交会留下「子任务已结束、父会话没收到结果」：中途崩溃后终态已写、
    /// 结果永远不落库（`docs/design/17-session-durability.md`「Child 终态」）。
    ///
    /// 批内顺序与远端一致：结果插入 → 接收方意图提升 → child 终态。插入与终态更新
    /// 都要求 child 仍 `active`，同一 child 的终态因此只写一次；批前读取只做快速
    /// no-op，批后按插入行数与既有事实归类。
    pub(super) async fn finalize_child_terminal_mq(
        &self,
        child: &ThreadId,
        status: peri_acp_types::thread::AgentStatus,
        work_state: peri_acp_types::thread::WorkState,
        target: &ThreadId,
        input: MqInput,
    ) -> SessionResourceResult<MqEnqueueOutcome> {
        self.writable()?;
        if input.payload.id() != input.id {
            return Err(super::invalid_input(
                "MQ payload id must match the queued message id",
            ));
        }
        let mut tx = self
            .database
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        self.require_session(&mut tx, child).await?;
        let message_id = input.id.as_uuid().to_string();
        let current = stored_agent_status(&mut tx, child).await?;
        if target != child {
            self.require_session(&mut tx, target).await?;
        }
        if current.is_terminal() {
            if let Some((owner, _)) = message_fact(&mut tx, &message_id).await? {
                if owner != target.as_str() {
                    return Err(crate::sessions::failure::conflict(
                        "message id already belongs to another thread's history",
                    ));
                }
            }
            if let Some(row) = mq_row_by_id(&mut tx, &message_id).await? {
                if row.0 != target.as_str() {
                    return Err(crate::sessions::failure::conflict(
                        "message id already belongs to another thread",
                    ));
                }
            }
            // 已终态 child 的重复/变化结算（含 panic 兜底）是成功 no-op：不覆盖终态、
            // 不追加结果行，只收敛残留工作意图。跨 thread 的结果 ID 冲突仍如实拒绝。
            converge_terminal_work_state(&mut tx, child, current).await?;
            tx.commit()
                .await
                .map_err(|_| super::commit_failure(Some(child.clone())))?;
            return Ok(crate::sessions::mq_rows::settled_without_write(input));
        }
        let payload =
            crate::sessions::mq_rows::payload_json(&input.payload, &input.plugin_selections)?;
        let policy = crate::sessions::mq_rows::policy_json(&input.policy);
        let ensures_processing = crate::sessions::mq_rows::grants_work(&input);
        let kind = crate::sessions::mq_rows::kind_token(input.kind)?;
        let source = crate::sessions::mq_rows::source_token(&input.source)?;
        let enqueued_at = crate::sessions::mq_rows::enqueued_at_now();
        let incoming = RawMqRow {
            id: &message_id,
            enqueued_at: &enqueued_at,
            kind: &kind,
            source: &source,
            policy_json: &policy,
            payload_json: &payload,
            original_draft: input.original_draft.as_deref(),
        };
        // 结果插入在前：0 行同时表示「结果已落地」「child 已终态」或「ID 跨 thread
        // 冲突」。后续写入都以 `active` 与结果行存在为前提，后到的结算不能覆盖终态或
        // 重复接纳；两张 `NOT EXISTS` 同时挡住别的 thread 已占用的结果 ID。
        let inserted = sqlx::query(INSERT_TERMINAL_RESULT_MQ_SQL)
            .bind(target.as_str())
            .bind(incoming.id)
            .bind(incoming.enqueued_at)
            .bind(incoming.kind)
            .bind(incoming.source)
            .bind(incoming.policy_json)
            .bind(incoming.payload_json)
            .bind(incoming.original_draft)
            .bind(child.as_str())
            .execute(&mut *tx)
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        let outcome = if inserted.rows_affected() == 1 {
            MqEnqueueOutcome {
                disposition: MqEnqueueDisposition::Inserted,
                entry: crate::sessions::mq_rows::decode_entry(incoming)?,
            }
        } else {
            // 0 行不是成功：先按既有事实归类。跨 thread 冲突在这里返回；同 ID 已落地
            // 返回 `AlreadyHandedOff`/`Existing`；都没有说明状态不可解释。
            match self.mq_enqueue_fact(&mut tx, target, &incoming).await? {
                Some(fact) => fact,
                None => {
                    return Err(crate::sessions::failure::conflict(
                        "child terminal settlement lost its active row",
                    ));
                }
            }
        };
        // 只有本次仍能把 child 从 `active` 写成终态时才继续；提升在终态之前，且只认
        // 目标 MQ 里仍存在的本次结果行（设计 §5.3）。
        if inserted.rows_affected() == 1 {
            if ensures_processing && target != child {
                sqlx::query(PROMOTE_RECEIVER_ON_TERMINAL_SQL)
                    .bind(target.as_str())
                    .bind(&message_id)
                    .bind(child.as_str())
                    .execute(&mut *tx)
                    .await
                    .map_err(|error| super::map_sqlx(&error))?;
            }
            let updated = sqlx::query(SETTLE_CHILD_TERMINAL_SQL)
                .bind(status.as_str())
                .bind(peri_time::now_utc_rfc3339())
                .bind(work_state.as_str())
                .bind(child.as_str())
                .execute(&mut *tx)
                .await
                .map_err(|error| super::map_sqlx(&error))?;
            if updated.rows_affected() != 1 {
                // 同一 `BEGIN IMMEDIATE` 内读到的不是终态且行存在，条件更新仍 0 行说明
                // 状态不可解释；不能把未写入报告成成功。
                return Err(crate::sessions::failure::conflict(
                    "child terminal settlement lost its active row",
                ));
            }
        }
        tx.commit()
            .await
            .map_err(|_| super::commit_failure(Some(child.clone())))?;
        Ok(outcome)
    }

    /// 无结果终态：`BEGIN IMMEDIATE` 内一次条件更新 `agent_status` 与 `work_state`。
    ///
    /// 条件 `agent_status = 'active'` 保证同一 child 的终态只写一次；已终态时收敛残留的
    /// `working` 并返回既有终态，不覆盖它。两步独立写入会留下 `Done + working`
    /// 或半完成终态，因此这里与 [`Self::finalize_child_terminal_mq`] 共用事务形状。
    pub(super) async fn settle_terminal_without_result_rows(
        &self,
        child: &ThreadId,
        status: peri_acp_types::thread::AgentStatus,
        work_state: peri_acp_types::thread::WorkState,
    ) -> SessionResourceResult<TerminalSettlementOutcome> {
        self.writable()?;
        let mut tx = self
            .database
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        self.require_session(&mut tx, child).await?;
        let current = stored_agent_status(&mut tx, child).await?;
        if current.is_terminal() {
            converge_terminal_work_state(&mut tx, child, current).await?;
            tx.commit()
                .await
                .map_err(|_| super::commit_failure(Some(child.clone())))?;
            return Ok(TerminalSettlementOutcome::AlreadyTerminal(current));
        }
        let updated = sqlx::query(
            "UPDATE threads SET agent_status = ?1, updated_at = ?2, work_state = ?3
             WHERE id = ?4 AND agent_status = 'active'",
        )
        .bind(status.as_str())
        .bind(peri_time::now_utc_rfc3339())
        .bind(work_state.as_str())
        .bind(child.as_str())
        .execute(&mut *tx)
        .await
        .map_err(|error| super::map_sqlx(&error))?;
        if updated.rows_affected() != 1 {
            // 同一 `BEGIN IMMEDIATE` 内读到的不是终态且行存在，条件更新仍 0 行说明
            // 状态不可解释；不能把未写入报告成成功。
            return Err(crate::sessions::failure::conflict(
                "child terminal settlement lost its active row",
            ));
        }
        tx.commit()
            .await
            .map_err(|_| super::commit_failure(Some(child.clone())))?;
        Ok(TerminalSettlementOutcome::Settled)
    }

    /// 关闭结算：写终态提醒与删除 MQ 行共用一次 `BEGIN IMMEDIATE`。
    ///
    /// 两次独立提交会留下「提醒已写、待发行还在」或反过来的半完成状态；这里失败即
    /// 全部不生效，下一次 close 从同一份事实重试。
    pub(super) async fn settle_retained_mq_rows(
        &self,
        thread_id: &ThreadId,
        reminders: &[peri_acp_types::session::RetainedReminder],
        rows: &[MqEntry],
    ) -> SessionResourceResult<()> {
        self.writable()?;
        let mut tx = self
            .database
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        self.require_session(&mut tx, thread_id).await?;
        for reminder in reminders {
            self.append_terminal_reminder_on(&mut tx, thread_id, reminder.id, &reminder.reminder)
                .await?;
        }
        for row in rows {
            let message_id = row.id.as_uuid().to_string();
            let Some(current) = mq_row_by_id(&mut tx, &message_id).await? else {
                // 并发 Receive 已结算：与 `receive` 的 `Missing` 同义，不是失败。
                continue;
            };
            let entry = entry_of(&current)?;
            if current.0 != thread_id.as_str()
                || !crate::sessions::mq_rows::is_same_watermark(&entry, &row.watermark())
            {
                continue;
            }
            sqlx::query(DELETE_THREAD_MQ_ROW_SQL)
                .bind(thread_id.as_str())
                .bind(&message_id)
                .bind(&entry.enqueued_at)
                .execute(&mut *tx)
                .await
                .map_err(|error| super::map_sqlx(&error))?;
        }
        tx.commit()
            .await
            .map_err(|_| super::commit_failure(Some(thread_id.clone())))?;
        Ok(())
    }

    pub(super) async fn mq_history_contains_id(
        &self,
        thread_id: &ThreadId,
        id: &MessageId,
    ) -> SessionResourceResult<bool> {
        let mut connection = self
            .database
            .pool
            .acquire()
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        Ok(message_fact(&mut connection, &id.as_uuid().to_string())
            .await?
            .is_some_and(|(owner, _)| owner == thread_id.as_str()))
    }

    pub(super) async fn clear_mq(&self, thread_id: &ThreadId) -> SessionResourceResult<()> {
        self.writable()?;
        let mut tx = self
            .database
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        self.require_session(&mut tx, thread_id).await?;
        sqlx::query(crate::sessions::canonical::DELETE_THREAD_MQ_BY_THREAD_SQL)
            .bind(thread_id.as_str())
            .execute(&mut *tx)
            .await
            .map_err(|error| super::map_sqlx(&error))?;
        tx.commit()
            .await
            .map_err(|_| super::commit_failure(Some(thread_id.clone())))?;
        Ok(())
    }
}

async fn mq_row_by_id(
    connection: &mut SqliteConnection,
    id: &str,
) -> SessionResourceResult<Option<MqRow>> {
    sqlx::query_as(SELECT_THREAD_MQ_BY_ID_SQL)
        .bind(id)
        .fetch_optional(&mut *connection)
        .await
        .map_err(|error| super::map_sqlx(&error))
}

/// 该 thread 是否有仍要求继续处理的待发行。
///
/// 待发事实就是 `thread_mq` 里的行；判定只看 typed policy，不按 kind 或来源猜。
async fn pending_ensures_processing(
    connection: &mut SqliteConnection,
    thread_id: &ThreadId,
    stopped: &[MessageId],
) -> SessionResourceResult<bool> {
    let rows: Vec<(String, String)> = sqlx::query_as(SELECT_THREAD_MQ_POLICIES_SQL)
        .bind(thread_id.as_str())
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| super::map_sqlx(&error))?;
    let stopped: std::collections::HashSet<_> =
        stopped.iter().map(|id| id.as_uuid().to_string()).collect();
    for (id, policy_json) in &rows {
        if !stopped.contains(id)
            && crate::sessions::mq_rows::policy_ensures_processing(policy_json)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn message_fact(
    connection: &mut SqliteConnection,
    id: &str,
) -> SessionResourceResult<Option<(String, String)>> {
    sqlx::query_as(SELECT_MESSAGE_ROW_SQL)
        .bind(id)
        .fetch_optional(&mut *connection)
        .await
        .map_err(|error| super::map_sqlx(&error))
}

/// 当前 `threads.agent_status`；调用方必须落在同一个事务里（判定与写入同一快照）。
async fn stored_agent_status(
    connection: &mut SqliteConnection,
    id: &ThreadId,
) -> SessionResourceResult<peri_acp_types::thread::AgentStatus> {
    let row: Option<(String,)> = sqlx::query_as("SELECT agent_status FROM threads WHERE id = ?1")
        .bind(id.as_str())
        .fetch_optional(&mut *connection)
        .await
        .map_err(|error| super::map_sqlx(&error))?;
    let Some((status,)) = row else {
        return Err(super::not_found());
    };
    status
        .parse()
        .map_err(|_| crate::sessions::failure::corrupt("stored agent status is not readable"))
}

/// 终态已提交时收敛残留的 `working`：同一事务内只改工作意图，不改写终态、不写 MQ。
///
/// 只动 `working`：`stopped` 是显式停止意图，`idle` 已是目标值。
async fn converge_terminal_work_state(
    connection: &mut SqliteConnection,
    child: &ThreadId,
    status: peri_acp_types::thread::AgentStatus,
) -> SessionResourceResult<()> {
    sqlx::query("UPDATE threads SET work_state = ?1 WHERE id = ?2 AND work_state = 'working'")
        .bind(peri_acp_types::thread::WorkState::after_agent_terminal(status).as_str())
        .bind(child.as_str())
        .execute(&mut *connection)
        .await
        .map_err(|error| super::map_sqlx(&error))?;
    Ok(())
}

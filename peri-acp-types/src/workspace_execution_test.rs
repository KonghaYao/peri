use super::*;

#[test]
fn cloned_job_holds_generation_even_after_the_prompt_finishes() {
    let slot = WorkspaceSlot::default();
    for epoch in 0..128 {
        let prompt = slot.try_acquire().unwrap();
        let job = prompt.clone();
        drop(prompt);
        assert!(slot.try_switch(epoch).is_err());
        assert_eq!(job.epoch, epoch);
        drop(job);
        let mut exclusive = slot.try_switch(epoch).unwrap();
        assert!(slot.try_acquire().is_err());
        assert!(slot.try_switch(epoch).is_err());
        exclusive.epoch += 1;
        exclusive.target_id = if epoch % 2 == 0 { "build" } else { "local" }.into();
        drop(exclusive);
        assert!(slot.try_switch(epoch).is_err());
        assert_eq!(slot.try_acquire().unwrap().epoch, epoch + 1);
    }
}

#[test]
fn failed_candidate_preserves_old_runtime_and_unknown_outcome_blocks_admission() {
    let slot = WorkspaceSlot::default();
    drop(slot.try_switch(0).unwrap());
    assert_eq!(slot.try_acquire().unwrap().epoch, 0);
    let exclusive = slot.try_switch(0).unwrap();
    slot.set_blocked(true);
    drop(exclusive);
    assert!(slot.try_acquire().is_err());
    assert!(slot.try_switch(0).is_err());
    let separate = WorkspaceSlot::default();
    separate.try_acquire().unwrap().mark_uncertain();
    assert!(separate.try_switch(0).is_err());
    assert_eq!(separate.try_acquire().unwrap().epoch, 0);
}

struct BrokenTransport;
#[async_trait]
impl BashTransport for BrokenTransport {
    async fn exec(&self, request: BashRequest, _: CancellationToken) -> Result<ExecStream> {
        let frames = match request.script.as_str() {
            "after" => vec![ExecEvent::Exit(0), ExecEvent::Stdout(vec![1])],
            "twice" => vec![ExecEvent::Exit(0), ExecEvent::Exit(0)],
            "large" => vec![
                ExecEvent::Stdout(vec![1, 2]),
                ExecEvent::Stderr(vec![3]),
                ExecEvent::Exit(0),
            ],
            _ => vec![ExecEvent::Stdout(vec![0])],
        };
        Ok(Box::pin(futures::stream::iter(frames.into_iter().map(Ok))))
    }
}

#[tokio::test]
async fn partial_overflow_or_ambiguous_completion_never_means_success() {
    let view = WorkspaceRuntime {
        transport: Some(Arc::new(BrokenTransport)),
        ..Default::default()
    };
    for script in ["after", "twice", "large", "truncated"] {
        let cancel = CancellationToken::new();
        let result = view
            .collect(
                BashRequest {
                    script: script.into(),
                    cwd: None,
                    timeout: None,
                },
                cancel.clone(),
                2,
            )
            .await;
        assert!(result.is_err(), "{script}");
        if script == "large" {
            assert!(cancel.is_cancelled());
        }
    }
}

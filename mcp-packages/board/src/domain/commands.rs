//! Only the embedded command executor touches Board state during an operation.
//! Client supplies the canonical local identity and never starts another write.
use rs_board::{
    core::{self, Request},
    BoardError, ClaimProof, Client, Message, Post, Result, TaskPage, TaskState, Thread,
};
use serde_json::{json, Value};
use std::time::Duration;

type Execute<'a> = dyn Fn(&Request) -> core::Result<Value> + 'a;

pub(super) struct TxClient<'a> {
    identity: Client,
    run: &'a Execute<'a>,
}

fn numeric(id: &str) -> Result<&str> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BoardError::new(400, "invalid_request", "expected a task ID").into());
    }
    Ok(id)
}

fn lost() -> rs_board::Error {
    BoardError::new(409, "claim_lost", "claim_lost: invalid lease proof").into()
}

// The SDK's private proof is serializable, even though its fields are opaque.
// Bind its token to the caller's exact task and epoch before any use.
fn authorize(id: &str, epoch: u64, proof: &ClaimProof, mut body: Value) -> Result<Value> {
    let mut stored = serde_json::to_value(proof)?;
    if stored["id"] != id || stored["epoch"] != epoch {
        return Err(lost());
    }
    body["epoch"] = json!(epoch);
    body["token"] = stored["token"].take();
    Ok(body)
}

impl<'a> TxClient<'a> {
    pub(super) fn new(identity: Client, run: &'a Execute<'a>) -> Self {
        Self { identity, run }
    }

    pub(super) fn as_profile(&self, profile: &str) -> Self {
        Self::new(self.identity.as_profile(profile), self.run)
    }

    pub(super) fn tasks(
        &self,
        channel: Option<&str>,
        after: &str,
        limit: usize,
    ) -> Result<TaskPage> {
        let mut request = self.identity.local_request("GET", "/tasks")?;
        // Set query fields directly so names and cursors cannot add parameters.
        request.query = json!({"state":"all","limit":limit.to_string()});
        if let Some(channel) = channel {
            request.query["channel"] = json!(channel);
        }
        if !after.is_empty() {
            request.query["after"] = json!(after);
        }
        Ok(serde_json::from_value((self.run)(&request)?)?)
    }

    fn read_thread(&self, id: &str, query: Value) -> Result<Thread> {
        let mut request = self
            .identity
            .local_request("GET", &format!("/messages/{}", numeric(id)?))?;
        request.query = query;
        Ok(serde_json::from_value((self.run)(&request)?)?)
    }

    pub(super) fn thread(&self, id: &str) -> Result<Thread> {
        self.read_thread(id, json!({}))
    }

    pub(super) fn thread_after(&self, id: &str, after: &str, limit: usize) -> Result<Thread> {
        self.read_thread(id, json!({"after":after,"limit":limit.to_string()}))
    }

    pub(super) fn send(&self, path: &str, body: Value) -> Result<Value> {
        let request = self.identity.local_request("POST", path)?.with_body(body);
        Ok((self.run)(&request)?)
    }

    pub(super) fn reply_with(&self, id: &str, post: Post) -> Result<()> {
        let mut body = serde_json::to_value(post)?;
        body["re"] = json!(numeric(id)?);
        self.send("/messages", body)?;
        Ok(())
    }

    fn action(&self, id: &str, action: &'static str, body: Value) -> Result<Value> {
        self.send(&format!("/tasks/{}/{action}", numeric(id)?), body)
    }

    pub(super) fn control(&self, id: &str, action: &'static str, body: Value) -> Result<Message> {
        let mut response = self.action(id, action, body)?;
        Ok(serde_json::from_value(response["task"].take())?)
    }

    pub(super) fn claim(
        &self,
        id: &str,
        epoch: u64,
        token: String,
        lease: Duration,
    ) -> Result<ClaimProof> {
        let mut reply = self.action(id, "claim", json!({"token":token,"lease":lease.as_secs()}))?;
        if reply["task"]["id"] != id || reply["claim"]["epoch"] != epoch {
            return Err(lost());
        }
        let mut proof = reply["claim"].take();
        proof["id"] = json!(id);
        Ok(serde_json::from_value(proof)?)
    }

    pub(super) fn renew(
        &self,
        id: &str,
        epoch: u64,
        proof: &mut ClaimProof,
        lease: Duration,
    ) -> Result<String> {
        let body = authorize(id, epoch, proof, json!({"lease":lease.as_secs()}))?;
        let mut reply = self.action(id, "renew", body)?;
        let until: String = serde_json::from_value(reply["until"].take())?;
        let mut updated = serde_json::to_value(&*proof)?;
        updated["until"] = json!(until);
        *proof = serde_json::from_value(updated)?;
        Ok(until)
    }

    pub(super) fn settle(
        &self,
        id: &str,
        epoch: u64,
        proof: &ClaimProof,
        state: TaskState,
        note: &str,
    ) -> Result<()> {
        let (action, body) = match state {
            TaskState::Ready => ("release", json!({})),
            TaskState::Blocked => ("block", json!({"reason":note})),
            TaskState::Failed => ("fail", json!({"reason":note})),
            TaskState::Completed => ("complete", json!({"result":note})),
            _ => return Err(BoardError::new(400, "invalid_request", "invalid settlement").into()),
        };
        self.action(id, action, authorize(id, epoch, proof, body)?)?;
        Ok(())
    }
}

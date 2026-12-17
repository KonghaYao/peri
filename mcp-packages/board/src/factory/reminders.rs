//! The scheduler has no client request key. Serialize with other project
//! mutations and reconcile by a stable label, including already fired rows.
use super::*;
impl Factory {
    pub(super) async fn reminder(
        &self,
        client: &rs_board::Client,
        args: &Value,
        key: &str,
    ) -> Result<Value> {
        let id = field(args, "taskId")?;
        let session = field(args, "_session")?;
        let text = field(args, "text")?;
        let delay = args["delaySeconds"]
            .as_u64()
            .filter(|v| (1..=604800).contains(v))
            .ok_or_else(|| invalid("delaySeconds must be between 1 and 604800"))?;
        let history = client.get(&format!("/schedules?all=1&re={id}")).await?;
        let schedules = history["schedules"]
            .as_array()
            .ok_or_else(|| invalid("invalid schedule list"))?;
        // The SDK may normalize mentions in stored text, so compare the
        // digest of the requested reminder, not its rendered representation.
        let digest = hex::encode(Sha256::digest(serde_json::to_vec(&(text, delay))?));
        let schedule = if let Some(existing) = schedules
            .iter()
            .find(|s| s["labels"]["peri.reminder"] == key)
        {
            if existing["labels"]["peri.payload"] != digest {
                return Err(invalid("requestId already used for another reminder"));
            }
            existing.clone()
        } else {
            if !Self::mentions(text).any(|name| self.receipts.employees.contains(name)) {
                return Err(invalid("name a current @employee in the reminder"));
            }
            let mut response = client.send("/schedules",json!({
                "re":id,"text":text,"in":format!("{delay}s"),
                "labels":{"peri.source":session,"peri.roster":self.receipts.feeds.generation.to_string(),
                    "peri.reminder":key,"peri.payload":digest}
            })).await?;
            response["schedule"].take()
        };
        Ok(
            json!({"taskId":id,"scheduleId":field(&schedule,"id")?,"state":schedule["state"],"at":schedule["first"]}),
        )
    }
}

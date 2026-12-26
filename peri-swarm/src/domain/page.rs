//! One keyset page of an Agents resource.

use serde::Serialize;

use super::ItemOrder;

/// Query window for the Agents resource lists.
///
/// `after` is the official id cursor and is exclusive in the selected order.
/// The order is over the resource id, which is unique and therefore a stable
/// total order. Implementations return at most `limit + 1` rows so the caller
/// can derive `has_more` without a second query.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
pub struct ResourceWindow {
    pub order: ItemOrder,
    pub after: Option<String>,
    pub limit: u32,
}

/// Default page size of every Agents resource list.
pub const DEFAULT_RESOURCE_LIMIT: u32 = 20;
/// Agents may carry a 3 MiB tool list per row, so their page stays small.
pub const MAX_AGENT_LIMIT: u32 = 20;
/// Templates, automations and invocations are small rows.
pub const MAX_RESOURCE_LIMIT: u32 = 100;

impl ResourceWindow {
    /// Gateway default for a resource page. The official SDK always sends an
    /// explicit `limit` when it auto-paginates.
    pub const DEFAULT_LIMIT: u32 = DEFAULT_RESOURCE_LIMIT;

    /// One page, newest first.
    #[must_use]
    pub fn desc(limit: u32) -> Self {
        Self {
            order: ItemOrder::Desc,
            after: None,
            limit,
        }
    }

    /// Rows to fetch: `limit + 1`, the truncation probe.
    #[must_use]
    pub fn fetch_limit(&self) -> u32 {
        self.limit.saturating_add(1)
    }
}

/// One `CursorPage<T>` page of an Agents resource.
///
/// Serialized by hand so one `has_more` value is emitted under both the
/// official snake_case name and the camelCase name the rest of the gateway
/// uses, matching [`crate::domain::SessionPage`].
#[derive(Clone, Debug, PartialEq)]
pub struct ResourcePage<T> {
    pub object: String,
    pub data: Vec<T>,
    pub has_more: bool,
    /// Id of the last row in page order; `None` on an empty page.
    pub next_cursor: Option<String>,
}

impl<T> ResourcePage<T> {
    #[must_use]
    pub fn new(data: Vec<T>, has_more: bool, next_cursor: Option<String>) -> Self {
        Self {
            object: "list".to_owned(),
            data,
            has_more,
            next_cursor,
        }
    }

    /// Split a `limit + 1` read into the page and its truncation flag.
    #[must_use]
    pub fn from_rows(mut rows: Vec<T>, limit: usize, id: impl Fn(&T) -> &str) -> Self {
        let has_more = rows.len() > limit;
        rows.truncate(limit);
        let next_cursor = rows.last().map(|row| id(row).to_owned());
        Self::new(rows, has_more, next_cursor)
    }
}

impl<T: Serialize> Serialize for ResourcePage<T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut page = serializer.serialize_struct("ResourcePage", 5)?;
        page.serialize_field("object", &self.object)?;
        page.serialize_field("data", &self.data)?;
        page.serialize_field("has_more", &self.has_more)?;
        page.serialize_field("hasMore", &self.has_more)?;
        page.serialize_field("nextCursor", &self.next_cursor)?;
        page.end()
    }
}

#[cfg(test)]
#[path = "page_test.rs"]
mod tests;

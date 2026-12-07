//! Build a controller `NODES_FILE` from a KonghaYao/herdr-compose manifest.
//!
//! herdr-compose owns SSH, remote process lifecycle, and loopback port forwards.
//! This module only maps `nodes.<id>.ports` (`controller:remote`) into the
//! static inventory the thin controller façade still needs for placement.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

use super::Problem;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventoryNode {
    pub id: String,
    pub endpoint: String,
    pub token_env: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ComposeFile {
    version: i64,
    #[serde(default)]
    name: Option<String>,
    nodes: BTreeMap<String, ComposeNode>,
    #[serde(default)]
    artifacts: Option<serde_norway::Value>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ComposeNode {
    #[serde(default)]
    ssh: Option<String>,
    #[serde(default)]
    command: Option<Vec<String>>,
    #[serde(default)]
    env: Option<BTreeMap<String, serde_norway::Value>>,
    #[serde(default)]
    ports: Option<Vec<String>>,
}

/// Default `token_env` for a compose node id: `box-a` → `BOX_A_TOKEN`.
pub fn default_token_env(node_id: &str) -> String {
    let mut name = String::with_capacity(node_id.len() + 6);
    for byte in node_id.bytes() {
        match byte {
            b'-' | b'.' => name.push('_'),
            b if b.is_ascii_alphanumeric() || b == b'_' => {
                name.push((b as char).to_ascii_uppercase());
            }
            _ => name.push('_'),
        }
    }
    name.push_str("_TOKEN");
    name
}

/// Read a herdr-compose YAML and emit controller inventory nodes.
///
/// Only nodes that declare at least one `local:remote` port pair become
/// inventory entries. The first local port is the controller loopback endpoint.
pub fn inventory_from_compose_yaml(text: &str) -> Result<Vec<InventoryNode>, Problem> {
    let file: ComposeFile =
        serde_norway::from_str(text).map_err(|e| Problem::invalid(e.to_string()))?;
    if file.version != 1 {
        return Err(Problem::invalid("herdr-compose version must be 1"));
    }
    let _ = (file.name, file.artifacts);
    let mut nodes = Vec::new();
    for (id, node) in &file.nodes {
        if !super::cluster::valid_name(id) {
            return Err(Problem::invalid(format!(
                "compose node id `{id}` is not a valid peri-sandbox node name"
            )));
        }
        let Some(ports) = node.ports.as_ref().filter(|ports| !ports.is_empty()) else {
            // Machine-only entries are valid for compose join, not for inventory.
            let _ = (&node.ssh, &node.command, &node.env);
            continue;
        };
        let local = parse_local_port(&ports[0]).ok_or_else(|| {
            Problem::invalid(format!(
                "nodes.{id}.ports: expected controller:remote TCP pair, got {:?}",
                ports[0]
            ))
        })?;
        nodes.push(InventoryNode {
            id: id.clone(),
            endpoint: format!("http://127.0.0.1:{local}"),
            token_env: default_token_env(id),
        });
    }
    if nodes.is_empty() {
        return Err(Problem::invalid(
            "herdr-compose manifest has no nodes with ports for the controller inventory",
        ));
    }
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(nodes)
}

pub fn inventory_from_compose_path(path: &Path) -> Result<Vec<InventoryNode>, Problem> {
    let text = std::fs::read_to_string(path).map_err(Problem::internal)?;
    inventory_from_compose_yaml(&text)
}

pub fn render_nodes_file(nodes: &[InventoryNode]) -> String {
    let mut out = String::from("nodes:\n");
    for node in nodes {
        out.push_str("  - id: ");
        out.push_str(&node.id);
        out.push('\n');
        out.push_str("    endpoint: ");
        out.push_str(&node.endpoint);
        out.push('\n');
        out.push_str("    token_env: ");
        out.push_str(&node.token_env);
        out.push('\n');
    }
    out
}

fn parse_local_port(spec: &str) -> Option<u16> {
    let (left, right) = spec.split_once(':')?;
    if left.is_empty()
        || right.is_empty()
        || !left.bytes().all(|b| b.is_ascii_digit())
        || !right.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let local = left.parse::<u16>().ok()?;
    let remote = right.parse::<u16>().ok()?;
    if local == 0 || remote == 0 {
        return None;
    }
    Some(local)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_env_from_node_id() {
        assert_eq!(default_token_env("box-a"), "BOX_A_TOKEN");
        assert_eq!(default_token_env("node_1"), "NODE_1_TOKEN");
    }

    #[test]
    fn maps_compose_ports_to_loopback_inventory() {
        let yaml = r#"
version: 1
name: peri-sandbox
nodes:
  box-b:
    ssh: ops@node-b.example
    command: ["/opt/peri/bin/peri-sandbox", "serve"]
    ports: ["18082:8081"]
  box-a:
    ports: ["18081:8081"]
"#;
        let nodes = inventory_from_compose_yaml(yaml).unwrap();
        assert_eq!(
            nodes,
            vec![
                InventoryNode {
                    id: "box-a".into(),
                    endpoint: "http://127.0.0.1:18081".into(),
                    token_env: "BOX_A_TOKEN".into(),
                },
                InventoryNode {
                    id: "box-b".into(),
                    endpoint: "http://127.0.0.1:18082".into(),
                    token_env: "BOX_B_TOKEN".into(),
                },
            ]
        );
        let rendered = render_nodes_file(&nodes);
        assert!(rendered.contains("endpoint: http://127.0.0.1:18081"));
        assert!(rendered.contains("token_env: BOX_B_TOKEN"));
    }

    #[test]
    fn sample_deploy_manifest_matches_example_nodes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../deploy/peri-sandbox-herdr");
        let nodes = inventory_from_compose_path(&root.join("herdr-compose.yml")).unwrap();
        assert_eq!(
            nodes,
            vec![
                InventoryNode {
                    id: "box-a".into(),
                    endpoint: "http://127.0.0.1:18081".into(),
                    token_env: "BOX_A_TOKEN".into(),
                },
                InventoryNode {
                    id: "box-b".into(),
                    endpoint: "http://127.0.0.1:18082".into(),
                    token_env: "BOX_B_TOKEN".into(),
                },
            ]
        );
        let example = std::fs::read_to_string(root.join("nodes.example.yaml")).unwrap();
        assert!(example.contains("endpoint: http://127.0.0.1:18081"));
        assert!(example.contains("token_env: BOX_B_TOKEN"));
    }

    #[test]
    fn rejects_portless_only_manifest() {
        let yaml = "version: 1\nnodes:\n  box-a:\n    ssh: kk@host\n";
        let err = inventory_from_compose_yaml(yaml).unwrap_err();
        assert!(err.to_string().contains("no nodes with ports"));
    }

    #[test]
    fn accepts_leading_zero_decimal_ports() {
        let yaml = r#"
version: 1
nodes:
  box-a:
    ports: ["018081:08081"]
"#;
        let nodes = inventory_from_compose_yaml(yaml).unwrap();
        assert_eq!(nodes[0].endpoint, "http://127.0.0.1:18081");
    }
}

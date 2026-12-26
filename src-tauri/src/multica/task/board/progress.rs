//! One explicit issue expansion. No claim, detail prefetch, or persistent flow mirror.
use super::*;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct IssueLocator {
    pub workspace_id: String,
    pub binding_generation: u64,
    pub runtime_id: String,
    pub registration_id: String,
    pub issue_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Progress {
    #[serde(flatten)]
    locator: IssueLocator,
    nodes: Vec<Node>,
}

// Wire and projection differ only in the optional executor, display fallback and schema names.
#[derive(Deserialize, Serialize)]
#[serde(rename_all(serialize = "camelCase"))]
pub(crate) struct Node {
    id: String,
    #[serde(default, skip_serializing)]
    key: Option<String>,
    #[serde(default)]
    name: Option<String>,
    state: String,
    #[serde(default)]
    round: u32,
    #[serde(default)]
    held: bool,
    blocked_category: Option<String>,
    reason: Option<String>,
    instructions: Option<String>,
    #[serde(default)]
    require_output: bool,
    #[serde(
        default,
        rename(deserialize = "output_schema"),
        deserialize_with = "fields"
    )]
    output_fields: Vec<OutputField>,
    #[serde(default, deserialize_with = "executor_name")]
    executor: Option<String>,
}

fn fields<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<OutputField>, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

fn executor_name<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned))
}

#[derive(Deserialize)]
struct Issue {
    id: uuid::Uuid,
    workspace_id: String,
    flow: Option<Flow>,
}

#[derive(Deserialize)]
struct Flow {
    nodes: Option<Vec<Node>>,
}

pub(crate) fn parse(
    bytes: &[u8],
    workspace: &str,
    issue_id: uuid::Uuid,
) -> Result<Vec<Node>, MulticaError> {
    let invalid = || MulticaError::NetworkFailed("invalid issue flow".into());
    let issue: Issue = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if issue.id != issue_id || issue.workspace_id != workspace {
        return Err(MulticaError::TaskNotFound);
    }
    let mut nodes = issue.flow.and_then(|flow| flow.nodes).unwrap_or_default();
    const MAX_PREVIEW_NODES: usize = 200;
    if nodes.len() > MAX_PREVIEW_NODES {
        return Err(invalid());
    }
    let mut seen = HashSet::new();
    for node in &mut nodes {
        if node.id.trim().is_empty() || !seen.insert((&node.id, node.round)) {
            return Err(invalid());
        }
        if node.name.as_deref().is_none_or(|s| s.trim().is_empty()) {
            node.name = Some(
                node.key
                    .take()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| node.id.clone()),
            );
        }
    }
    Ok(nodes)
}

#[tauri::command]
pub(crate) async fn get_remote_issue_progress<R: Runtime>(
    app: AppHandle<R>,
    locator: IssueLocator,
) -> CommandResult<Progress> {
    let issue = uuid::Uuid::parse_str(&locator.issue_id)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or_else(|| ipc_error(MulticaError::TaskNotFound))?;
    read(
        app,
        locator.workspace_id.clone(),
        locator.binding_generation,
        Some(locator.registration_id.clone()),
        Access::IssueDetail,
        move |source, binding, _| {
            if binding.scope.runtime_id != locator.runtime_id {
                return Err(MulticaError::RuntimeOffline);
            }
            let nodes = source.progress(binding, issue)?;
            Ok(Progress { locator, nodes })
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn projects_nodes_of_the_requested_issue_only_without_private_outputs() {
        let id = uuid::Uuid::new_v4();
        let data = json!({"id":id, "workspace_id":"w", "flow":{"nodes":[
            {"id":"dev", "name":"Develop", "state":"running", "round":1, "executor":{"name":"Dev", "id":"private"}, "output":"private"},
            {"id":"case", "key":"testcase", "state":"pending", "instructions":"Prepare cases", "output_schema":[{"key":"report","type":"file","required":true}]},
            {"id":"test", "state":"ready", "held":true, "reason":"Wait", "output_schema":null}
        ]}}).to_string();
        let nodes = parse(data.as_bytes(), "w", id).unwrap();
        let value = json!(nodes);
        assert_eq!(value[0]["executor"], "Dev");
        assert_eq!(value[1]["name"], "testcase");
        assert_eq!(value[1]["outputFields"][0]["kind"], "file");
        assert_eq!(value[2]["held"], true);
        assert!(!value.to_string().contains("private"));
        assert!(parse(data.as_bytes(), "other", id).is_err());
        assert!(parse(data.as_bytes(), "w", uuid::Uuid::new_v4()).is_err());
        let empty = json!({"id": id, "workspace_id":"w"}).to_string();
        assert!(parse(empty.as_bytes(), "w", id).unwrap().is_empty());
    }

    #[test]
    fn oversized_flow_is_not_returned_as_a_misleading_partial_workflow() {
        let id = uuid::Uuid::new_v4();
        let mut nodes: Vec<_> = (0..200)
            .map(|i| json!({"id":i.to_string(),"state":"pending"}))
            .collect();
        let body = |rows: &[serde_json::Value]| {
            json!({"id":id,"workspace_id":"w","flow":{"nodes":rows}}).to_string()
        };
        assert_eq!(parse(body(&nodes).as_bytes(), "w", id).unwrap().len(), 200);
        nodes.push(json!({"id":"extra","state":"pending"}));
        assert!(parse(body(&nodes).as_bytes(), "w", id).is_err());
    }
}

//! Structural graph projection. Branch admission status belongs to the branch,
//! not to all its worker stages (the latter execute sequentially in a child run).
use super::*;

/// Canvas-only ids must never shadow a worker id. Allocate from the definition,
/// not the trace, so the authored and observed projections agree.
struct Markers {
    start: String,
    joins: HashMap<String, String>,
    branches: HashMap<(String, String), String>,
}

impl Markers {
    fn for_workflow(workflow: &WorkflowDsl) -> Self {
        let mut used: HashSet<String> = workflow.nodes.iter().map(|n| n.id().to_owned()).collect();
        let mut reserve = |mut id: String| {
            while !used.insert(id.clone()) {
                id.push('#');
            }
            id
        };
        let mut markers = Self {
            start: reserve("$start".into()),
            joins: HashMap::new(),
            branches: HashMap::new(),
        };
        for node in &workflow.nodes {
            if let NodeDsl::ParallelGroup(g) = node {
                markers
                    .joins
                    .insert(g.id.clone(), reserve(format!("$join:{}", g.id)));
                for b in &g.branches {
                    markers.branches.insert(
                        (g.id.clone(), b.id.clone()),
                        reserve(format!("$branch:{}:{}", g.id, b.id)),
                    );
                }
            }
        }
        markers
    }
}

fn marker(id: String, kind: &str, label: &str) -> GraphNodeVm {
    GraphNodeVm {
        id,
        round_id: None,
        node_id: None,
        sequence: None,
        label: label.into(),
        node_type: kind.into(),
        status: None,
        outcome: None,
        runtime_display: runtime_display_vm(None, None, false, None, false),
        attempt_id: None,
        outer_node_id: None,
        outer_attempt_id: None,
        attempt_count: 0,
        attempts: vec![],
        artifact_count: 0,
        attachment_count: 0,
        current: false,
        retryable: false,
        icon_key: None,
        session_mode: None,
        continue_from_node_id: None,
        dynamic_summary: None,
        dynamic_group_id: None,
    }
}

fn connect(graph: &mut GraphVm, from: &str, to: &str) {
    graph.edges.push(GraphEdgeVm {
        definition_source: None,
        from: from.into(),
        to: to.into(),
        label: "success".into(),
        traversal_count: 0,
        last_outcome: None,
        blocked_reason: None,
    });
}

pub(super) fn add_structure(graph: &mut GraphVm, workflow: &WorkflowDsl) {
    for (id, kind) in [("$end", "end"), ("$new-round", "new-round")] {
        if graph.edges.iter().any(|e| e.to == id) {
            graph.nodes.push(marker(id.into(), kind, id));
        }
    }
    if !workflow
        .nodes
        .iter()
        .any(|n| matches!(n, NodeDsl::ParallelGroup(_)))
    {
        return;
    }
    let ids = Markers::for_workflow(workflow);
    graph
        .nodes
        .push(marker(ids.start.clone(), "start", "$start"));
    connect(graph, &ids.start, &workflow.entry);
    for node in &workflow.nodes {
        let NodeDsl::ParallelGroup(group) = node else {
            continue;
        };
        let join = &ids.joins[&group.id];
        graph
            .nodes
            .push(marker(join.clone(), "parallel-join", &group.id));
        for edge in &mut graph.edges {
            if edge.from == group.id {
                edge.from.clone_from(join);
            }
        }
        for branch in &group.branches {
            let header = &ids.branches[&(group.id.clone(), branch.id.clone())];
            graph
                .nodes
                .push(marker(header.clone(), "parallel-branch", &branch.id));
            connect(graph, &group.id, header);
            let mut previous = header.as_str();
            for stage in &branch.stages {
                connect(graph, previous, stage);
                previous = stage;
            }
            connect(graph, previous, join);
        }
    }
}

pub(super) fn round_projection(
    app: &App,
    task_id: &str,
    run: &RunState,
    round: &RoundState,
    workflow: &WorkflowDsl,
    observed: GraphVm,
) -> GraphVm {
    let mut graph = workflow_graph_vm(app, workflow);
    // Keep traversal data for declared outer transitions only. The outer trace orders
    // group attempts, not their children; it must never imply an edge between siblings.
    let ids = Markers::for_workflow(workflow);
    // AI-DYNAMIC may appear before or after the fixed group. Preserve its own
    // observed dependency graph; those nodes are not authored branch workers.
    let dynamic_ids: HashSet<_> = workflow
        .nodes
        .iter()
        .filter_map(|node| match node {
            NodeDsl::AiDynamic(dynamic) => Some(dynamic.id.as_str()),
            _ => None,
        })
        .collect();
    let (expanded, ordinary): (Vec<_>, Vec<_>) = observed.nodes.into_iter().partition(|n| {
        n.outer_node_id
            .as_deref()
            .is_some_and(|id| dynamic_ids.contains(id))
    });
    let expanded_ids: HashSet<_> = expanded.iter().map(|n| n.id.as_str()).collect();
    let mut traversals = HashMap::new();
    let mut dynamic_edges = Vec::new();
    for mut edge in observed.edges {
        if let Some(join) = ids.joins.get(edge.from.as_str()) {
            edge.from.clone_from(join);
        }
        if expanded_ids.contains(edge.from.as_str()) || expanded_ids.contains(edge.to.as_str()) {
            dynamic_edges.push(edge);
        } else {
            traversals.insert(
                (edge.from.clone(), edge.to.clone(), edge.label.clone()),
                edge,
            );
        }
    }
    graph.groups.extend(observed.groups);
    graph.nodes.extend(expanded);
    for edge in &mut graph.edges {
        if let Some(observed) =
            traversals.remove(&(edge.from.clone(), edge.to.clone(), edge.label.clone()))
        {
            let source = edge.definition_source.take();
            *edge = observed;
            edge.definition_source = source;
        }
    }
    graph.edges.extend(dynamic_edges);
    let mut observations: HashMap<_, _> = ordinary.into_iter().map(|n| (n.id.clone(), n)).collect();
    let indexes: HashMap<_, _> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.clone(), i))
        .collect();
    for node in &workflow.nodes {
        let Some(vm) = observations.remove(node.id()) else {
            continue;
        };
        if let (NodeDsl::ParallelGroup(group), Some(attempt)) = (node, vm.attempt_id.as_deref()) {
            if let Some(state) =
                dynamic_graph_state_optional(app, task_id, &run.id, &round.id, &group.id, attempt)
            {
                for leaf in &state.nodes {
                    let Some(id) = leaf.workflow_id.as_deref() else {
                        continue;
                    };
                    let Some(&i) = ids
                        .branches
                        .get(&(group.id.clone(), id.to_owned()))
                        .and_then(|key| indexes.get(key))
                    else {
                        continue;
                    };
                    let branch = &mut graph.nodes[i];
                    let status = enum_label(&leaf.status);
                    let outcome = leaf.outcome.map(|o| enum_label(&o));
                    branch.current = vm.current && state.run.current_node_ids.contains(&leaf.id);
                    branch.runtime_display = runtime_display_vm(
                        Some(&status),
                        outcome.as_deref(),
                        branch.current,
                        leaf.pause_reason.as_ref().map(enum_label).as_deref(),
                        false,
                    );
                    branch.status = Some(status);
                    branch.outcome = outcome;
                }
                if let Some(&i) = indexes.get(&ids.joins[&group.id]) {
                    if vm.outcome.is_some() {
                        graph.nodes[i].runtime_display = vm.runtime_display.clone();
                        graph.nodes[i].status.clone_from(&vm.status);
                        graph.nodes[i].outcome.clone_from(&vm.outcome);
                    }
                }
            }
        }
        if let Some(&i) = indexes.get(node.id()) {
            graph.nodes[i] = vm;
        }
    }
    graph
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_definition_keeps_serial_and_parallel_route_endpoints_and_source_ids() {
        let temp = tempfile::tempdir().unwrap();
        let app = App::new(camino::Utf8PathBuf::from_path_buf(temp.path().into()).unwrap());
        for parallel in [false, true] {
            let mut nodes = vec![serde_json::json!({"id":"report", "type":"worker"})];
            if parallel {
                nodes.extend([serde_json::json!({"id":"gate", "type":"parallel-group", "branches":[{"id":"counts","stages":["q"]},{"id":"dates","stages":["d"]}]}),
                    serde_json::json!({"id":"q", "type":"worker"}), serde_json::json!({"id":"d", "type":"worker"})]);
            }
            let source = if parallel { "gate" } else { "report" };
            let mut edges = vec![
                serde_json::json!({"from":source,"on":"failure","to":"$new-round","new_round_entry":source}),
                serde_json::json!({"from":"report","on":"success","to":"$end"}),
            ];
            if parallel {
                edges.extend([
                    serde_json::json!({"from":"gate","on":"success","to":"report"}),
                    serde_json::json!({"from":"report","on":"failure","to":"gate"}),
                ]);
            }
            let workflow: WorkflowDsl = serde_json::from_value(serde_json::json!({"version":"0.1","id":"routes","entry":source,"nodes":nodes,"edges":edges})).unwrap();
            let graph = workflow_graph_vm(&app, &workflow);
            for edge in &graph.edges {
                for endpoint in [&edge.from, &edge.to] {
                    assert_eq!(
                        graph.nodes.iter().filter(|n| &n.id == endpoint).count(),
                        1,
                        "missing or duplicate endpoint: {endpoint}"
                    );
                }
            }
            let failure = graph.edges.iter().find(|e| e.to == "$new-round").unwrap();
            assert_eq!(failure.from, if parallel { "$join:gate" } else { source });
            assert_eq!(
                serde_json::to_value(failure).unwrap()["definitionSource"],
                source
            );
            if parallel {
                assert!(
                    graph
                        .edges
                        .iter()
                        .any(|e| e.from == "report" && e.to == "gate" && e.label == "failure")
                );
            }
        }
    }

    #[test]
    fn structural_endpoints_do_not_shadow_author_nodes() {
        let temp = tempfile::tempdir().unwrap();
        let app = App::new(camino::Utf8PathBuf::from_path_buf(temp.path().into()).unwrap());
        let workflow: WorkflowDsl = serde_json::from_value(serde_json::json!({
            "version":"0.1", "id":"markers", "entry":"gate",
            "nodes":[{"id":"gate","type":"parallel-group","branches":[
                {"id":"a","stages":["$start"]},{"id":"b","stages":["$branch:gate:a"]}]},
                {"id":"$start","type":"worker"},{"id":"$branch:gate:a","type":"worker"},
                {"id":"$join:gate","type":"worker"}],
            "edges":[{"from":"gate","on":"success","to":"$join:gate"},
                {"from":"$join:gate","on":"success","to":"$end"}]
        }))
        .unwrap();
        let graph = workflow_graph_vm(&app, &workflow);
        let ids: HashSet<_> = graph.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids.len(), graph.nodes.len());
        let join = graph
            .nodes
            .iter()
            .find(|n| n.node_type == "parallel-join")
            .unwrap();
        assert!(
            graph
                .edges
                .iter()
                .any(|e| e.from == join.id && e.to == "$join:gate")
        );
    }

    #[test]
    fn workflow_definition_draws_declared_parallel_paths_not_completion_order() {
        let temp = tempfile::tempdir().unwrap();
        let app = App::new(camino::Utf8PathBuf::from_path_buf(temp.path().into()).unwrap());
        let workflow: WorkflowDsl = serde_json::from_value(serde_json::json!({
            "version": "0.1", "id": "regression", "entry": "checks",
            "nodes": [
                {"id":"checks", "type":"parallel-group", "branches":[
                    {"id":"api", "stages":["unit","contract"]}, {"id":"web", "stages":["ui"]}
                ]},
                {"type":"worker", "id":"unit"}, {"type":"worker", "id":"contract"},
                {"type":"worker", "id":"ui"}, {"type":"worker", "id":"report"}
            ], "edges":[{"from":"checks","on":"success","to":"report"}, {"from":"report","on":"success","to":"$end"}]
        })).unwrap();
        let graph = workflow_graph_vm(&app, &workflow);
        let edges: HashSet<_> = graph
            .edges
            .iter()
            .map(|e| (e.from.as_str(), e.to.as_str()))
            .collect();
        assert!(edges.contains(&("$start", "checks")));
        assert!(edges.contains(&("unit", "contract")));
        assert!(
            edges.contains(&("contract", "$join:checks"))
                && edges.contains(&("ui", "$join:checks"))
        );
        assert!(edges.contains(&("$join:checks", "report")));
        assert!(!edges.contains(&("contract", "ui")) && !edges.contains(&("checks", "report")));
        for node in &graph.nodes {
            if node.id.starts_with('$') {
                assert!(node.node_id.is_none() && node.attempt_id.is_none());
            }
        }
    }
}

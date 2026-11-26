use serde_json::json;

use crate::graph::{
    WorkflowEdge, WorkflowEdgeKind, WorkflowGraph, WorkflowNode, WorkflowNodeData, WorkflowNodeKind,
};

// Stable system template ids. These ids are persisted by workflow_runs.workflow_id.
pub const OPENWIKI_BOOTSTRAP_ID: &str = "8f1f2f0c-0e58-4c7c-8dc1-000000000006";

#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowTemplate {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub graph: WorkflowGraph,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleTemplate {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub prompt_template: &'static str,
}

pub fn built_in_templates() -> Vec<WorkflowTemplate> {
    vec![openwiki_bootstrap()]
}

/// Internal repository-owned template. It is not an Issue Workflow preset.
/// Per-run roots, language, skills and fresh session bindings are frozen by the
/// server without modifying this shared definition.
pub fn openwiki_bootstrap() -> WorkflowTemplate {
    use crate::graph::{ConditionBranch, ConditionDecisionSource, TransformMode};
    let nodes = [
        ("start", WorkflowNodeKind::Start),
        ("generate", WorkflowNodeKind::Agent),
        ("review", WorkflowNodeKind::Agent),
        ("decision", WorkflowNodeKind::Condition),
        ("pass", WorkflowNodeKind::Transform),
        ("refine", WorkflowNodeKind::Agent),
        ("publish", WorkflowNodeKind::End),
    ]
    .into_iter()
    .map(|(id, kind)| {
        let mut data = WorkflowNodeData {
            display_name: Some(id.into()),
            include_workflow_context: Some(false),
            ..Default::default()
        };
        if kind == WorkflowNodeKind::Agent {
            data.executor_config = Some(json!({"executor":"CODEX", "execution_mode": if id == "review" {"code"} else {"goal"}}));
            data.prompt_template = Some(format!("LVK-managed OpenWiki {id} phase"));
        }
        if kind == WorkflowNodeKind::Condition {
            data.decision_source = Some(ConditionDecisionSource::OpenWikiCoverageReview);
            data.branches = Some(
                [("pass", "pass"), ("refine", "needs_refinement")]
                    .into_iter()
                    .map(|(target, verdict)| ConditionBranch {
                        id: Some(verdict.into()),
                        target_node_id: Some(target.into()),
                        condition: Some(verdict.into()),
                    })
                    .collect(),
            );
        }
        if kind == WorkflowNodeKind::Transform {
            data.mode = Some(TransformMode::Template);
            data.template =
                Some("Review recorded; publication retains its quality warnings".into());
        }
        WorkflowNode {
            id: id.into(),
            kind,
            data,
            position: None,
        }
    })
    .collect();
    let edges = [
        ("start", "generate"),
        ("generate", "review"),
        ("review", "decision"),
        ("decision", "pass"),
        ("decision", "refine"),
        ("pass", "publish"),
        ("refine", "publish"),
    ]
    .into_iter()
    .map(|(source, target)| WorkflowEdge {
        id: format!("{source}-{target}"),
        source: source.into(),
        source_handle: None,
        target: target.into(),
        target_handle: None,
        kind: if source == "decision" {
            WorkflowEdgeKind::ConditionBranch
        } else {
            WorkflowEdgeKind::Default
        },
        data: None,
    })
    .collect();
    WorkflowTemplate {
        id: OPENWIKI_BOOTSTRAP_ID,
        name: "OpenWiki Bootstrap",
        description: "Repository-managed independent coverage review and optional refinement before publication.",
        graph: WorkflowGraph {
            version: 2,
            nodes,
            edges,
            router_executor_config: None,
            canvas: None,
        },
    }
}

pub fn role_templates() -> Vec<RoleTemplate> {
    vec![
        RoleTemplate {
            id: "architect",
            name: "Architect",
            description: "Plans structure, boundaries, and implementation sequence.",
            prompt_template: "Design the implementation approach for the issue.",
        },
        RoleTemplate {
            id: "researcher",
            name: "Researcher",
            description: "Inspects the codebase and gathers relevant context.",
            prompt_template: "Research the issue and summarize the useful code context.",
        },
        RoleTemplate {
            id: "implementer",
            name: "Implementer",
            description: "Makes focused code changes for the requested task.",
            prompt_template: "Implement the requested change using the provided plan and context.",
        },
        RoleTemplate {
            id: "reviewer",
            name: "Reviewer",
            description: "Reviews changes for correctness, risk, and missing tests.",
            prompt_template: "Review the current changes and report concrete issues.",
        },
        RoleTemplate {
            id: "fixer",
            name: "Fixer",
            description: "Applies targeted fixes after review or failed verification.",
            prompt_template: "Fix the reported issues with the smallest safe change.",
        },
        RoleTemplate {
            id: "custom",
            name: "Custom",
            description: "Uses the workflow node prompt without a predefined role.",
            prompt_template: "",
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validation::validate_graph;

    #[test]
    fn built_in_templates_are_valid() {
        for template in built_in_templates() {
            validate_graph(&template.graph).expect(template.name);
        }
    }

    #[test]
    fn built_in_templates_only_seed_internal_openwiki_bootstrap() {
        let templates = built_in_templates();

        assert_eq!(
            templates
                .iter()
                .map(|template| template.id)
                .collect::<Vec<_>>(),
            vec![OPENWIKI_BOOTSTRAP_ID,]
        );
    }

    #[test]
    fn role_templates_include_required_v1_roles() {
        let ids: Vec<_> = role_templates().iter().map(|role| role.id).collect();

        assert!(ids.contains(&"architect"));
        assert!(ids.contains(&"researcher"));
        assert!(ids.contains(&"implementer"));
        assert!(ids.contains(&"reviewer"));
        assert!(ids.contains(&"fixer"));
        assert!(ids.contains(&"custom"));
    }
}

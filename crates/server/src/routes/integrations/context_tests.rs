use db::models::integration::{
    IntegrationIssueSnapshot, IntegrationPayload, IntegrationSelection, IntegrationSource,
};

use super::*;

pub(in super::super) fn frozen_run() -> IntegrationRun {
    let sources = [1, 2]
        .into_iter()
        .map(|n| {
            let id = Uuid::new_v4();
            let commit = n.to_string().repeat(40);
            IntegrationSource {
                selection: IntegrationSelection {
                    card_id: id,
                    workspace_id: Uuid::new_v4(),
                    expected_commit: commit.clone(),
                },
                branch: format!("source-{n}"),
                commit,
                title: format!("Issue {n}"),
                description: Some(format!("historical description {n}")),
                issue_snapshot: Some(IntegrationIssueSnapshot {
                    issue_id: id,
                    simple_id: format!("LOCAL-{n}"),
                    title: format!("Issue {n}"),
                    version_id: Uuid::new_v4(),
                    version_revision: n,
                    body: format!("採用した本文 {n}"),
                    acceptance_criteria: Some(format!("受入条件 {n}")),
                    acceptance_result: Some(format!("受入結果 {n}")),
                    frozen_at: "2026-12-13T00:00:00Z".into(),
                }),
                retry_context: None,
                status_id: Uuid::new_v4(),
                requirements_revision: n,
                event_ids: vec![],
                related_workspaces: vec![],
                done_result: None,
            }
        })
        .collect();
    IntegrationRun {
        id: Uuid::new_v4(),
        request_key: "test".into(),
        project_id: Uuid::new_v4(),
        repository_id: Uuid::new_v4(),
        storage_identity: "/git/common".into(),
        target_ref: "refs/heads/main".into(),
        status: "integrating".into(),
        workspace_id: Some(Uuid::new_v4()),
        session_id: Some(Uuid::new_v4()),
        agent_run_id: Some(Uuid::new_v4()),
        payload: sqlx::types::Json(IntegrationPayload {
            sources,
            observed_target: "a".repeat(40),
            ..Default::default()
        }),
        cancel_requested: false,
        error: None,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

#[test]
fn repeated_re_adoption_preserves_original_material_without_copying_worker_history() {
    let mut run = frozen_run();
    let original = run.payload.sources[0].clone();
    run.payload.reference_materials = Some(json!({"public_manifests":[{
        "workspace_id":original.selection.workspace_id,"selected_commit":original.commit,
        "events":[{"summary":"original CM"}]
    }]}));
    for n in 3..=5 {
        let mut retry = frozen_run();
        retry.payload.sources.truncate(1);
        let selected = &mut retry.payload.sources[0];
        selected.commit = n.to_string().repeat(40);
        selected.issue_snapshot.as_mut().unwrap().body = "generated".into();
        let workspace = selected.selection.workspace_id;
        let inputs = super::super::admission::original_inputs(&run);
        assert_eq!(inputs["sources"].as_array().unwrap().len(), 2);
        assert_eq!(inputs["change_manifests"].as_array().unwrap().len(), 1);
        retry.payload.reference_materials = Some(json!({
            "prior_integrations":{workspace.to_string():inputs},
            "public_manifests":[{"workspace_id":workspace,"selected_commit":selected.commit}],
        }));
        retry
            .payload
            .retained
            .insert("semantic_summary".into(), json!("old report"));
        for section in [Section::Issues, Section::ChangeManifests] {
            let page = context_page(&retry, section, None, None, None).unwrap();
            let content = page["content"].as_str().unwrap();
            assert!(
                content.contains(&original.commit) && content.contains(&n.to_string().repeat(40))
            );
            assert!(!content.contains("old report"));
            assert!(content.contains(if matches!(section, Section::Issues) {
                "採用した本文 1"
            } else {
                "original CM"
            }));
        }
        run = retry;
    }
}

#[test]
fn worker_request_accepts_bound_stdio_calls_and_rejects_legacy_arguments() {
    let workspace = Uuid::new_v4();
    let agent = Uuid::new_v4();
    let decode = |mut fields: Value| {
        fields["workspace_id"] = json!(workspace);
        fields["agent_run_id"] = json!(agent);
        serde_json::from_slice::<WorkerRequest>(&serde_json::to_vec(&fields).unwrap())
    };
    let status = decode(json!({"action":"get_auto_merge_context"})).unwrap();
    assert_eq!(status.workspace_id, workspace);
    assert_eq!(status.agent_run_id, agent);
    assert!(matches!(
        status.operation,
        WorkerOperation::GetAutoMergeContext(ContextInput {
            section: Section::Status,
            offset: None,
            limit: None,
            expected_revision: None
        })
    ));
    let page = decode(json!({
        "action":"get_auto_merge_context","section":"change_manifests","offset":120,
        "limit":u64::MAX,"expected_revision":"rev"
    }))
    .unwrap();
    let WorkerOperation::GetAutoMergeContext(ContextInput {
        section: Section::ChangeManifests,
        offset,
        limit,
        expected_revision,
    }) = page.operation
    else {
        panic!("expected change_manifests")
    };
    assert_eq!(offset, Some(120));
    assert_eq!(limit, Some(u64::MAX));
    assert_eq!(expected_revision.as_deref(), Some("rev"));
    for action in ["prepare_wiki", "publish_auto_merge"] {
        for key in [
            "submit".to_owned(),
            Uuid::new_v4().to_string(),
            format!("{agent}/submit"),
        ] {
            let request = decode(json!({"action":action,"request_id":key})).unwrap();
            let (name, id) = match request.operation {
                WorkerOperation::PrepareWiki(WriteInput { request_id }) => {
                    ("prepare_wiki", request_id)
                }
                WorkerOperation::PublishAutoMerge(WriteInput { request_id }) => {
                    ("publish_auto_merge", request_id)
                }
                other => panic!("unexpected worker operation: {other:?}"),
            };
            assert_eq!(name, action);
            assert_eq!(id, key);
        }
        assert!(decode(json!({"action":action})).is_err());
        for field in [
            "expected_commit",
            "code_commit",
            "wiki_commit",
            "reason",
            "command",
            "section",
            "reference_section",
            "target_branch",
        ] {
            let mut request = json!({"action":action,"request_id":"submit"});
            request[field] = json!("unexpected");
            assert!(decode(request).is_err(), "{action} {field}");
        }
    }
    for action in [
        "inspect",
        "verify",
        "skip",
        "prepare_archive",
        "publish",
        "auto_merge_action",
    ] {
        assert!(
            decode(json!({"action":action,"request_id":"old"})).is_err(),
            "{action}"
        );
    }
    for mut fields in [
        json!({"request_id":"read"}),
        json!({"section":"sources"}),
        json!({"reference_section":"materials"}),
        json!({"limit":-1}),
        json!({"limit":1.5}),
        json!({"offset":-1}),
        json!({"offset":u64::MAX}),
    ] {
        fields["action"] = json!("get_auto_merge_context");
        assert!(decode(fields).is_err());
    }
}

#[test]
fn status_returns_only_execution_and_publication_state() {
    let mut run = frozen_run();
    let key = Uuid::new_v4();
    let commit = "b".repeat(40);
    run.payload.history = vec![
        json!({"input":{"action":"verify"},"state":"recorded","candidate_commit":"historical"}),
        json!({"input":{"action":"prepare_wiki"},"state":"recorded","request_id":key,"candidate_commit":commit}),
    ];
    run.payload.result_commit = Some("c".repeat(40));
    let status =
        |run: &IntegrationRun| context_page(run, Section::Status, None, None, None).unwrap();
    let page = status(&run);
    assert_eq!(page["section"], "status");
    assert_eq!(page["status"], "integrating");
    assert_eq!(page["wiki_base"], commit);
    assert_eq!(page["preparation_request_id"], key.to_string());
    assert!(page["published_commit"].is_null());
    for field in [
        "sources",
        "history",
        "issue_archive_enabled",
        "content",
        "revision",
        "next_offset",
        "reference_materials",
    ] {
        assert!(page.get(field).is_none(), "{field}");
    }
    run.payload.published = true;
    assert_eq!(status(&run)["published_commit"], "c".repeat(40));
    for (offset, limit, revision) in [
        (Some(0), None, None),
        (None, Some(1), None),
        (None, None, Some("old")),
    ] {
        assert!(context_page(&run, Section::Status, offset, limit, revision).is_err());
    }
}

fn read_all(run: &IntegrationRun, section: Section, limit: Option<u64>) -> Value {
    let first = context_page(run, section, None, limit, None).unwrap();
    let revision = first["revision"].as_str().unwrap().to_owned();
    let total = first["total_characters"].as_u64().unwrap();
    let mut page = first;
    let mut content = String::new();
    let mut offset = 0u64;
    loop {
        assert_eq!(page["section"], json!(section));
        assert_eq!(page["revision"], revision);
        assert_eq!(page["offset"], offset);
        assert_eq!(page["total_characters"], total);
        assert!(page.get("status").is_none());
        let chunk = page["content"].as_str().unwrap();
        let length = (total - offset).min(limit.unwrap_or(8000).min(16000));
        assert_eq!(chunk.chars().count() as u64, length);
        content.push_str(chunk);
        offset += length;
        assert_eq!(page["has_more"], offset < total);
        if offset == total {
            assert!(page["next_offset"].is_null());
            break;
        }
        assert_eq!(page["next_offset"], offset);
        page = context_page(run, section, Some(offset as u32), limit, Some(&revision)).unwrap();
    }
    serde_json::from_str(&content).unwrap()
}

#[test]
fn both_reference_sections_round_trip_long_unicode_material_across_sources() {
    let mut run = frozen_run();
    let mut manifests = vec![];
    for source in &mut run.payload.sources {
        let issue = source.issue_snapshot.as_mut().unwrap();
        issue.body.push_str(&"🧪検証e\u{301}\"\n".repeat(3100));
        let event_id = Uuid::new_v4();
        source.event_ids.push(event_id);
        manifests.push(json!({
            "workspace_id":source.selection.workspace_id, "selected_commit":source.commit,
            "events":[{"event_id":event_id,"semantics":{"summary":"保守🗂️".repeat(5000)}}],
            "unavailable_event_ids":[]
        }));
    }
    run.payload.reference_materials =
        Some(json!({"public_manifests":manifests,"auto_merge_skill":"old skill"}));
    let issues = run.payload.sources.iter().map(|source| json!({
        "workspace_id":source.selection.workspace_id,"commit":source.commit,"issue":source.issue_snapshot
    })).collect::<Vec<_>>();
    for limit in [None, Some(4093), Some(u64::MAX)] {
        assert_eq!(read_all(&run, Section::Issues, limit), json!(issues));
        assert_eq!(
            read_all(&run, Section::ChangeManifests, limit),
            json!(manifests)
        );
    }
}

#[test]
fn continuation_binds_run_section_and_frozen_content() {
    let mut run = frozen_run();
    let first = context_page(&run, Section::Issues, None, Some(1), None).unwrap();
    let revision = first["revision"].as_str().unwrap();
    let resume = |run: &IntegrationRun, section| {
        context_page(run, section, Some(1), Some(20), Some(revision))
    };
    assert!(context_page(&run, Section::Issues, None, Some(0), None).is_err());
    assert!(context_page(&run, Section::Issues, Some(1), None, None).is_err());
    assert!(context_page(&run, Section::Issues, Some(u32::MAX), None, Some(revision)).is_err());
    assert!(context_page(&run, Section::Issues, None, None, Some("stale")).is_err());
    assert!(resume(&run, Section::ChangeManifests).is_err());
    run.status = "stopped".into();
    assert!(resume(&run, Section::Issues).is_ok());
    let mut other = run.clone();
    other.id = Uuid::new_v4();
    assert!(resume(&other, Section::Issues).is_err());
    run.payload.sources[0]
        .issue_snapshot
        .as_mut()
        .unwrap()
        .acceptance_result = Some("改訂".into());
    assert!(resume(&run, Section::Issues).is_err());
}

#[test]
fn legacy_references_return_frozen_fragments_and_mark_missing_snapshots() {
    let mut run = frozen_run();
    run.payload.sources[0].issue_snapshot = None;
    run.payload.sources[0].event_ids.push(Uuid::new_v4());
    run.payload.reference_materials = Some(json!({"auto_merge_skill":"legacy skill"}));
    let issues = read_all(&run, Section::Issues, None);
    assert_eq!(issues[0]["issue"]["snapshot_unavailable"], true);
    assert_eq!(issues[0]["issue"]["body"], "historical description 1");
    assert!(issues[0]["issue"].get("acceptance_result").is_none());
    assert_eq!(issues[1]["issue"]["acceptance_result"], "受入結果 2");
    let cms = read_all(&run, Section::ChangeManifests, None);
    assert_eq!(cms[0]["snapshot_unavailable"], true);
    assert_eq!(
        cms[0]["unavailable_event_ids"],
        json!(run.payload.sources[0].event_ids)
    );
    assert!(!cms.to_string().contains("legacy skill"));
}

#[test]
fn historical_payload_preserves_reports_and_receipts_without_reinjecting_them() {
    let mut run = frozen_run();
    let mut old = json!(run.payload.0);
    old["semantic_summary"] = json!("legacy report");
    old["evidence"] = json!([{"result":"failed","command":"legacy check"}]);
    old["history"] = json!([{"input":{"action":"verify"},"state":"recorded"}]);
    old["sources"][0]["retry_context"] = json!("legacy retry");
    run.payload.0 = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(json!(run.payload.0), old);
    for section in [Section::Status, Section::Issues, Section::ChangeManifests] {
        let page = context_page(&run, section, None, None, None).unwrap();
        assert!(!page.to_string().contains("legacy"));
    }
}

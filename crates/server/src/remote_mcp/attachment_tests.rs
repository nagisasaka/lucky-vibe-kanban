use super::*;

#[test]
fn attachment_catalog_has_issue_scope_host_file_contract_and_no_legacy_tools() {
    let catalog = tools();
    let upload = catalog
        .iter()
        .find(|tool| tool.name == attachments::UPLOAD)
        .unwrap();
    let upload = serde_json::to_value(upload).unwrap();
    assert_eq!(upload["_meta"]["openai/fileParams"], json!(["file"]));
    assert_eq!(upload["annotations"]["readOnlyHint"], false);
    let schema = &upload["inputSchema"];
    assert_eq!(schema["additionalProperties"], false);
    assert!(schema["properties"].get("path").is_none());
    let file = &schema["properties"]["file"];
    assert_eq!(file["required"], json!(["download_url", "file_id"]));
    for name in ["download_url", "file_id", "mime_type", "file_name"] {
        assert_eq!(file["properties"][name]["type"], "string");
    }
    for old in [
        "upload_attachment",
        "place_attachments",
        "get_attachment_operation",
    ] {
        assert!(!catalog.iter().any(|tool| tool.name == old));
    }
    for name in [attachments::LIST, attachments::GET] {
        let tool = catalog.iter().find(|tool| tool.name == name).unwrap();
        let tool = serde_json::to_value(tool).unwrap();
        assert_eq!(
            tool["_meta"]["securitySchemes"][0]["scopes"],
            json!(["lvk:read"])
        );
    }
}

#[tokio::test]
async fn remote_attachment_scope_and_legacy_parameters_reject_before_side_effects() {
    let (_directory, remote, _, _, target, issue, repo) = launch_tests::fixture(false).await;
    let (_, auth, provider) = tests::fixture().await;
    let http = environment_tests::serve(remote.clone(), auth).await;
    let upload = json!({
        "project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),
        "original_name":"evidence.txt","data_base64":"YWJj"
    });
    let (status, _) = http
        .rpc(
            "read-only",
            "tools/call",
            json!({"name":attachments::UPLOAD,"arguments":upload}),
        )
        .await;
    assert_eq!(status, 403);
    let (status, _) = http
        .rpc(
            "expired",
            "tools/call",
            json!({"name":attachments::UPLOAD,"arguments":upload}),
        )
        .await;
    assert_eq!(status, 401);
    let mut remote_path = upload.clone();
    remote_path["path"] = json!(".lvk/local/a.txt");
    assert_eq!(
        http.call("runtime", attachments::UPLOAD, remote_path).await["isError"],
        true
    );
    let mut out_of_scope = upload.clone();
    out_of_scope["project_id"] = json!(Uuid::new_v4());
    let rejected = http
        .call("runtime", attachments::UPLOAD, out_of_scope)
        .await;
    assert_eq!(
        rejected["structuredContent"]["error"]["category"],
        "permission"
    );

    let request_id = Uuid::new_v4();
    let mut start = launch_tests::start_args(&remote, &target, issue, repo).await;
    start["request_id"] = json!(request_id);
    let mut old_start = start.clone();
    old_start["attachment_ids"] = json!([]);
    let old_change = json!({
        "project_id":target.project_id,"workspace_id":target.workspace_id,
        "session_id":target.session_id,"agent_run_id":target.agent_run_id,
        "request_id":request_id,"prompt":"Continue work","attachment_ids":[Uuid::new_v4()]
    });
    for (name, args) in [
        ("start_workspace", old_start),
        ("continue_session", old_change.clone()),
        ("steer_run", old_change),
    ] {
        let result = http.call("runtime", name, args).await;
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(
            result["structuredContent"]["error"]["category"],
            "validation"
        );
        assert_eq!(result["structuredContent"]["error"]["outcome"], "failed");
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM remote_mcp_operations")
            .fetch_one(&remote.pool)
            .await
            .unwrap(),
        0,
    );
    assert_eq!(
        http.value("start_workspace", start).await["status"],
        "succeeded"
    );
    provider.abort();
}

#[cfg(target_os = "linux")]
fn pdf_fixture() -> Vec<u8> {
    use std::fmt::Write;

    let mut pdf = "%PDF-1.4\n".to_owned();
    let mut offsets = Vec::new();
    for (index, object) in [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 144 144] /Resources << >> >>",
    ]
    .into_iter()
    .enumerate()
    {
        offsets.push(pdf.len());
        writeln!(pdf, "{} 0 obj\n{object}\nendobj", index + 1).unwrap();
    }
    let xref = pdf.len();
    pdf.push_str("xref\n0 4\n0000000000 65535 f \n");
    for offset in offsets {
        writeln!(pdf, "{offset:010} 00000 n ").unwrap();
    }
    writeln!(
        pdf,
        "trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
    )
    .unwrap();
    pdf.into_bytes()
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires a fresh attachment-fixture-* instance and isolated cache"]
async fn isolated_mcp_issue_attachment_round_trip() -> anyhow::Result<()> {
    use std::{fs, os::unix::fs::symlink, path::PathBuf, process::Command};

    use anyhow::ensure;
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    use tower::ServiceExt;
    use utils::mcp_connection::STDIO_RESPONSE_LIMIT;

    use crate::routes::local_remote::issue_attachments;

    let root = PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
    ensure!(
        root.is_absolute()
            && root
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("attachment-fixture-")
            && !root.join("data/db.v2.sqlite").exists()
    );
    ensure!(PathBuf::from(std::env::var("XDG_CACHE_HOME")?).starts_with(&root));
    ensure!(std::env::var("LVK_ACCESS_DEPLOYMENT").as_deref() == Ok("local"));
    ensure!(std::env::var("LVK_AUTH_MODE").as_deref() == Ok("local"));
    ensure!(
        std::env::var("LVK_PUBLIC_URL")
            .unwrap_or_default()
            .is_empty()
    );

    let shutdown = tokio_util::sync::CancellationToken::new();
    let deployment = DeploymentImpl::new(shutdown.clone()).await?;
    let result = async {
        let pool = &deployment.db().pool;
        let project = Uuid::from_u128(1);
        let other_project = Uuid::from_u128(2);
        let issue = Uuid::new_v4();
        let other_issue = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let source = root.join("workspace");
        fs::create_dir_all(source.join(".lvk/local"))?;
        fs::create_dir(source.join(".lvk/shared"))?;
        fs::create_dir(source.join("folder"))?;
        ensure!(Command::new("mkfifo").arg(source.join("pipe")).status()?.success());
        fs::write(source.join("summary.txt"), b"workspace evidence")?;
        fs::write(source.join(".lvk/local/finding.txt"), b"isolated finding")?;
        fs::write(source.join(".lvk/shared/private.txt"), b"blocked shared")?;
        fs::write(source.join(".git"), b"managed gitfile")?;
        fs::write(root.join("outside.txt"), b"outside")?;
        symlink(root.join("outside.txt"), source.join("outside-link"))?;
        symlink("../shared", source.join(".lvk/local/shared-link"))?;
        fs::hard_link(source.join(".git"), source.join("git-alias.txt"))?;
        let large = fs::File::create(source.join("large.txt"))?;
        large.set_len(20 * 1024 * 1024 + 1)?;

        for (id, key) in [(project, "MAT"), (other_project, "OTHER")] {
            sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'material fixture',?)")
                .bind(id).bind(key).execute(pool).await?;
        }
        let status = Uuid::new_v4();
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Todo','blue',0)")
            .bind(status).bind(project).execute(pool).await?;
        for (id, number) in [(issue, 1), (other_issue, 2)] {
            sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,description,sort_order) VALUES(?,?,?,?,?,'material','agreed body',0)")
                .bind(id).bind(project).bind(number).bind(format!("MAT-{number}")).bind(status).execute(pool).await?;
        }
        sqlx::query("INSERT INTO workspaces(id,branch,container_ref,workspace_kind,container_ownership) VALUES(?,'fixture',?,'direct_folder','external')")
            .bind(workspace).bind(source.to_str()).execute(pool).await?;
        let link = || sqlx::query("INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)")
            .bind(workspace).bind(project).bind(issue).execute(pool);
        link().await?;

        let version = || sqlx::query_as::<_, (Uuid, i64)>(
            "SELECT v.id,v.revision FROM issue_versions v JOIN local_issues i ON v.id=i.current_version_id WHERE i.id=?",
        ).bind(issue).fetch_one(pool);
        let initial_version = version().await?;

        let data = utils::assets::asset_dir();
        let access = server_access::Access::from_env(pool.clone(), data.clone())?;
        let token = fs::read_to_string(data.join("access-internal.token"))?;
        let session=Uuid::new_v4();
        let run=Uuid::new_v4();
        let attempt=Uuid::new_v4();
        sqlx::query("INSERT INTO sessions(id,workspace_id) VALUES(?,?)").bind(session).bind(workspace).execute(pool).await?;
        super::runtime_write_tests::insert_run(pool,session,workspace,run).await;
        let turn=Uuid::new_v4();
        sqlx::query("INSERT INTO agent_turns(id,agent_run_id,request_id,intent) VALUES(?,?,?,'initial')").bind(turn).bind(run).bind(Uuid::new_v4()).execute(pool).await?;
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status) VALUES(?,?,?,?,?,1,'launch','stdio_rpc',1,1,'{}','{}','running')").bind(attempt).bind(run).bind(turn).bind(Uuid::new_v4()).bind(attempt.to_string()).execute(pool).await?;
        sqlx::query("INSERT INTO agent_run_state(agent_run_id,state_schema_version,reducer_version,last_run_attempt_number,last_event_sequence,state_json,last_run_attempt_id) VALUES(?,1,1,1,1,'{}',?)").bind(run).bind(attempt).execute(pool).await?;
        let app = access.layer(configured_router(deployment.clone(), access.clone(),crate::execution_hosts::Hosts::new(deployment.db().pool.clone()))?.merge(Router::new().nest("/api", Router::new()
            .nest("/local", issue_attachments::router()))
            .with_state(deployment.clone())));
        let stdio_rpc = |tool: &str, args: Value, context: Option<Uuid>, id: Value| {
            let app = app.clone();
            let token = token.clone();
            let cwd=source.to_str().unwrap().to_owned();
            let rpc=json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":tool,"arguments":args}});
            async move {
                let mut req = Request::post(native_issue::PATH).header("host","127.0.0.1")
                    .header("content-type","application/json").header("accept","application/json, text/event-stream")
                    .header("mcp-protocol-version","2025-03-26").header("x-lvk-internal-token",token.trim());
                if let Some(workspace)=context {req=req.header("x-lvk-workspace",workspace.to_string())
                    .header("x-lvk-run",run.to_string()).header("x-lvk-attempt",attempt.to_string()).header("x-lvk-stdio-cwd",reqwest::Url::from_directory_path(cwd).unwrap().as_str());}
                let response=app.oneshot(req.body(Body::from(rpc.to_string()))?).await?;
                ensure!(response.status()==StatusCode::OK,"{}",response.status());
                let body = to_bytes(response.into_body(), STDIO_RESPONSE_LIMIT).await?;
                let value: Value = serde_json::from_slice(&body)?;
                ensure!(value["id"] == id);
                Ok::<_, anyhow::Error>((body.len(), value["result"].clone()))
            }
        };
        let stdio = |tool: &str, args: Value, context: Option<Uuid>| {
            let call = stdio_rpc(tool, args, context, json!(1));
            async move { Ok::<_, anyhow::Error>(call.await?.1) }
        };
        let (mut remote, auth, provider) = tests::fixture().await;
        remote.pool = pool.clone();
        let http = environment_tests::serve(remote.clone(), auth).await;
        // Exercise the native HTTP context and issuer boundary on the same linked fixture.
        let self_issue = stdio("get_issue", json!({}), Some(workspace)).await?;
        assert_eq!(self_issue["structuredContent"]["id"], json!(issue));
        for (limit,expected) in [(7,7),(10000,200),(u64::MAX,200)] {
            let args=json!({"project_id":project,"limit":limit});
            let native=stdio("list_issues",args.clone(),Some(workspace)).await?;
            assert_eq!(native["structuredContent"]["limit"],expected,"{native}");
            assert_eq!(http.value("list_issues",args).await["limit"],expected);
        }
        for limit in [json!(0),json!(-1),json!(1.5)] {
            let args=json!({"issue_id":issue,"limit":limit});
            ensure!(stdio("get_issue",args.clone(),Some(workspace)).await?["isError"]==true);
            ensure!(http.call("runtime","get_issue",args).await["isError"]==true);
        }
        let comment = json!({"issue_id":issue,"message":"one-off via stdio"});
        let created = stdio("create_issue_comment",comment.clone(),Some(workspace)).await?;
        let generated = &created["structuredContent"]["request_id"];
        ensure!(serde_json::from_value::<Uuid>(generated.clone()).is_ok(),"{created}");
        let lookup = stdio("get_operation",json!({"request_id":generated}),Some(workspace)).await?;
        assert_eq!(lookup["structuredContent"]["result"],created["structuredContent"]["result"]);
        let mut keyed = comment;
        keyed["request_id"] = json!("review-711");
        let local = stdio("create_issue_comment",keyed.clone(),Some(workspace)).await?;
        assert_eq!(local["structuredContent"]["status"],"succeeded","{local}");
        keyed["request_id"] = json!(format!("{run}/review-711"));
        let replay = stdio("create_issue_comment",keyed,Some(workspace)).await?;
        assert_eq!(replay["structuredContent"]["result"],local["structuredContent"]["result"]);
        let self_project = stdio("get_project", json!({}), Some(workspace)).await?;
        assert_eq!(self_project["structuredContent"]["id"], json!(project));
        let stale = stdio("get_issue", json!({"issue_id":"MAT-1"}), Some(Uuid::new_v4())).await?;
        assert_eq!(stale["structuredContent"]["error"]["recovery"], "reconnect_current_run");
        let png = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/public/favicon.png"))?;
        let attach_url = format!("/api/local/projects/{project}/issues/{issue}/attachments");
        let boundary = "lvk-test-image-boundary";
        let mut multipart = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"from-ui.png\"\r\nContent-Type: image/png\r\n\r\n").into_bytes();
        multipart.extend_from_slice(&png);
        multipart.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let response = app.clone().oneshot(Request::post(&attach_url)
            .header("host", "127.0.0.1")
            .header("x-lvk-internal-token", token.trim())
            .header("x-lvk-csrf", "local")
            .header("content-type", format!("multipart/form-data; boundary={boundary}"))
            .body(Body::from(multipart))?).await?;
        ensure!(response.status() == StatusCode::OK);
        let value: Value = serde_json::from_slice(&to_bytes(response.into_body(), 4096).await?)?;
        let ui_id = value["data"]["id"].clone();
        let target = json!({"project_id":project,"issue_id":issue,"attachment_id":ui_id});
        sqlx::query("INSERT INTO interaction_settings VALUES(1,1,?)")
            .bind(json!({"get_issue_attachment":{"after":"Check the attachment."}}).to_string())
            .execute(pool).await?;
        let check_attachment = |result: &Value| {
            assert_eq!(result["content"].as_array().unwrap().len(), 2);
            let metadata = serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(metadata, result["structuredContent"]);
            assert_eq!(metadata["post_call_instructions"], "Check the attachment.");
        };
        let result = http.call("read-only", attachments::GET, target.clone()).await;
        check_attachment(&result);
        ensure!(result["isError"] == false);
        ensure!(result["content"][1]["type"] == "image");
        ensure!(result["content"][1]["mimeType"] == "image/png");
        ensure!(STANDARD.decode(result["content"][1]["data"].as_str().unwrap())? == png);

        let document = pdf_fixture();
        let request_id = Uuid::new_v4();
        let upload = json!({
            "project_id":project,"issue_id":issue,"request_id":request_id,
            "original_name":"from-mcp.pdf","data_base64":STANDARD.encode(&document),
            "expected_sha256":format!("{:x}", Sha256::digest(&document))
        });
        let (left, right) = tokio::join!(
            http.value(attachments::UPLOAD, upload.clone()),
            http.value(attachments::UPLOAD, upload.clone()),
        );
        let saved = if left["status"] == "succeeded" { &left } else { &right };
        ensure!(saved["status"] == "succeeded", "{left} {right}");
        let document_id = saved["result"]["attachment_id"].clone();
        let settled = http.settle_project(project, request_id).await;
        ensure!(settled["result"]["attachment_id"] == document_id);
        let repeat = http.value(attachments::UPLOAD, upload.clone()).await;
        ensure!(repeat["result"]["attachment_id"] == document_id);
        let mut by_key = upload.clone();
        by_key["project_id"] = json!("MAT");
        by_key["issue_id"] = json!("mat-1");
        assert_eq!(http.value(attachments::UPLOAD, by_key).await, *saved);
        let lookup = stdio("get_operation", json!({"request_id":request_id}), Some(workspace)).await?;
        assert_eq!(lookup["structuredContent"]["error"]["category"], "not_found");
        let (denied, _) = http.rpc("foreign", "tools/call", json!({"name":"create_issue_version",
            "arguments":{"request_id":request_id,"issue_id":issue,"source_version_id":initial_version.0}})).await;
        assert!(matches!(denied, 401 | 403));

        for (field, value) in [
            ("issue_id", json!(other_issue)),
            ("original_name", json!("changed.pdf")),
            ("data_base64", json!(STANDARD.encode(b"different"))),
        ] {
            let mut conflict = upload.clone();
            conflict.as_object_mut().unwrap().remove("expected_sha256");
            conflict[field] = value;
            let rejection = http.call("runtime", attachments::UPLOAD, conflict).await;
            ensure!(rejection["structuredContent"]["error"]["category"] == "conflict", "{rejection}");
        }
        for (field, value) in [
            ("original_name", json!("../unsafe.pdf")),
            ("expected_sha256", json!("c".repeat(64))),
            ("file", json!({"file_id":"fixture","download_url":"https://blocked.invalid/?sig=secret"})),
            ("data_base64", json!("invalid***")),
        ] {
            let mut invalid = upload.clone();
            invalid["request_id"] = json!(Uuid::new_v4());
            invalid[field] = value;
            let result = http.call("runtime", attachments::UPLOAD, invalid).await;
            ensure!(result["isError"] == true);
            ensure!(!result.to_string().contains("sig=secret"));
        }
        let result = stdio(attachments::GET, json!({"issue_id":issue,"attachment_id":document_id}), None).await?;
        ensure!(result["content"][1]["type"] == "resource");
        ensure!(result["content"][1]["resource"]["mimeType"] == "application/pdf");
        ensure!(result["content"][1]["resource"]["uri"] == format!("urn:uuid:{}", document_id.as_str().unwrap()));
        ensure!(STANDARD.decode(result["content"][1]["resource"]["blob"].as_str().unwrap())? == document);
        let download = result["structuredContent"]["download_path"].as_str().unwrap();
        let response = app.clone().oneshot(Request::get(download)
            .header("host", "127.0.0.1").header("x-lvk-internal-token", token.trim())
            .header("x-lvk-csrf", "local").body(Body::empty())?).await?;
        ensure!(response.status() == StatusCode::OK);
        ensure!(to_bytes(response.into_body(), 4096).await?.as_ref() == document);

        let path_args = |path: &str| json!({"issue_id":issue,"request_id":Uuid::new_v4(),"path":path});
        let mut workspace_attachment = Value::Null;
        for (path, expected) in [("./summary.txt", b"workspace evidence".as_slice()), (".lvk/local/finding.txt", b"isolated finding")] {
            let args = path_args(path);
            let result = stdio(attachments::UPLOAD, args.clone(), Some(workspace)).await?;
            ensure!(result["isError"] == false, "{result}");
            let receipt = &result["structuredContent"];
            ensure!(receipt["status"] == "succeeded");
            ensure!(receipt["result"]["placed"] == false);
            ensure!(receipt["result"]["attachment"]["original_name"] == path.split('/').next_back().unwrap());
            workspace_attachment = receipt["result"]["attachment_id"].clone();
            let replay = stdio(attachments::UPLOAD, args.clone(), Some(workspace)).await?;
            ensure!(replay["structuredContent"]["result"]["attachment_id"] == workspace_attachment);
            let downloaded = stdio(attachments::GET, json!({"issue_id":issue,"attachment_id":workspace_attachment}), None).await?;
            ensure!(downloaded["content"][1]["text"].as_str().unwrap().as_bytes() == expected);
            ensure!(fs::read(source.join(path))? == expected);
            fs::write(source.join(path), b"changed at the same path")?;
            let changed = stdio(attachments::UPLOAD, args, Some(workspace)).await?;
            assert_eq!(changed["structuredContent"]["error"]["category"], "conflict");
        }
        for path in [
            "../outside.txt","/etc/hosts","outside-link",".git","git-alias.txt",
            ".lvk/shared/private.txt",".lvk/local/shared-link/private.txt",".lvk/local/../shared/private.txt",
            ".lvk/local", "folder", "pipe", "large.txt",
        ] {
            let result = stdio(attachments::UPLOAD, path_args(path), Some(workspace)).await?;
            ensure!(result["isError"] == true, "{path}");
            ensure!(!result.to_string().contains(source.to_str().unwrap()));
        }
        let args = path_args("summary.txt");
        ensure!(stdio(attachments::UPLOAD, args.clone(), None).await?["isError"] == true);
        for (field, value) in [
            ("issue_id", json!(other_issue)), ("project_id", json!(other_project)),
            ("data_base64", json!("YWJj")), ("workspace_id", json!(workspace)),
        ] {
            let mut invalid = args.clone();
            invalid[field] = value;
            ensure!(stdio(attachments::UPLOAD, invalid, Some(workspace)).await?["isError"] == true);
        }
        sqlx::query("UPDATE workspaces SET archived=1 WHERE id=?").bind(workspace).execute(pool).await?;
        ensure!(stdio(attachments::UPLOAD, args.clone(), Some(workspace)).await?["isError"] == true);
        sqlx::query("UPDATE workspaces SET archived=0 WHERE id=?").bind(workspace).execute(pool).await?;
        sqlx::query("DELETE FROM local_workspace_links WHERE workspace_id=?").bind(workspace).execute(pool).await?;
        ensure!(stdio(attachments::UPLOAD, args, Some(workspace)).await?["isError"] == true);
        let unlinked = stdio("get_issue", json!({}), Some(workspace)).await?;
        assert!(unlinked["structuredContent"]["error"]["message"].as_str().unwrap().contains("target_required"));
        assert_eq!(stdio("get_issue", json!({"issue_id":"MAT-1"}), Some(workspace)).await?["structuredContent"]["id"], json!(issue));
        let missing = stdio("get_project", json!({}), Some(workspace)).await?;
        assert_eq!(missing["structuredContent"]["error"]["message"], "project_required: supply project_id");

        // The same preflight snapshot must fail under the write transaction if
        // linkage changes before saving, even if the file was already read.
        let stale = deployment.file().store_issue_file_with_source(
            b"already read", "stale.txt", project, issue, Some((workspace, source.to_str().unwrap())),
        ).await;
        ensure!(matches!(stale, Err(services::services::file::FileError::WorkspaceSourceChanged)));
        let orphan = deployment.file().store_workspace_file(b"workspace-only", "orphan.txt", workspace, &source).await?;
        link().await?;
        let listed = http.call("read-only", attachments::LIST, json!({"project_id":project,"issue_id":issue,"limit":3})).await;
        let page = &listed["structuredContent"];
        ensure!(page["items"][0]["id"] == ui_id && page["items"].as_array().unwrap().len() == 3);
        let next = http.value(attachments::LIST, json!({"project_id":project,"issue_id":issue,"cursor":page["next_cursor"]})).await;
        ensure!(next["items"].as_array().unwrap().len() == 1);
        ensure!(next["items"][0]["id"] == workspace_attachment);
        let response = app.clone().oneshot(Request::get(&attach_url)
            .header("host", "127.0.0.1").header("x-lvk-internal-token", token.trim())
            .header("x-lvk-csrf", "local").body(Body::empty())?).await?;
        ensure!(response.status() == StatusCode::OK);
        let ui_listing: Value = serde_json::from_slice(&to_bytes(response.into_body(), 16 * 1024).await?)?;
        ensure!(ui_listing["data"].as_array().unwrap().iter().any(|file| file["id"] == workspace_attachment));
        for (p, i, id) in [(project, other_issue, ui_id.clone()), (other_project, issue, ui_id.clone()), (project, issue, json!(orphan.id))] {
            let wrong = http.call("read-only", attachments::GET, json!({"project_id":p,"issue_id":i,"attachment_id":id})).await;
            ensure!(wrong["isError"] == true);
        }
        ensure!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM workspaces").fetch_one(pool).await? == 1);
        ensure!(sqlx::query_scalar::<_, Uuid>("SELECT id FROM sessions").fetch_all(pool).await? == [session]);
        ensure!(sqlx::query_scalar::<_, Uuid>("SELECT id FROM agent_runs").fetch_all(pool).await? == [run]);
        ensure!(sqlx::query_scalar::<_, String>("SELECT description FROM local_issues WHERE id=?").bind(issue).fetch_one(pool).await? == "agreed body");
        ensure!(version().await? == initial_version);
        for (name, original) in [
            ("report.md", "# 日本語\r\n".as_bytes()),
            ("report.json", br#"{"ok":true}"#.as_slice()),
            ("report.csv", b"id,name\r\n1,example\r\n"),
            ("source.rs", b"fn main() {}\n"),
            ("generic.bin", b"UTF-8 in a generic MIME"),
            ("extensionless", b"UTF-8 without a known MIME"),
            ("mislabeled.png", b"\xef\xbb\xbftext\r\n\x01\x0c"),
        ] {
            let attachment = deployment.file().store_issue_file(original, name, project, issue).await?;
            let result = stdio(attachments::GET, json!({"attachment_id":attachment.id}), Some(workspace)).await?;
            ensure!(result["isError"] == false, "{name}");
            ensure!(result["content"][1]["type"] == "text", "{name}");
            ensure!(result["content"][1]["text"].as_str().unwrap().as_bytes() == original, "{name}");
            ensure!(result["structuredContent"]["attachment"]["mime_type"] == json!(attachment.mime_type));
        }

        // The optional private input is copied from the authenticated HTTP
        // original for this isolated run. It is never checked into the repository.
        if let Some(path) = std::env::var_os("LVK_TEST_ISSUE_ATTACHMENT_ORIGINAL") {
            let original = fs::read(path)?;
            ensure!(original.len() == 113_609 && std::str::from_utf8(&original)?.chars().count() == 58_572);
            let attachment = deployment.file().store_issue_file(&original, "MCP-review.md", project, issue).await?;
            let args = json!({"issue_id":issue,"attachment_id":attachment.id});
            for result in [
                stdio(attachments::GET, args.clone(), Some(workspace)).await?,
                http.call("read-only", attachments::GET, args).await,
            ] {
                ensure!(result["content"][1]["type"] == "text");
                ensure!(result["content"][1]["text"].as_str().unwrap().as_bytes() == original);
            }
            eprintln!("LOCAL-610 original matched in full on both routes, SHA-256 {:x}", Sha256::digest(&original));
        }

        let mut large_png = png.clone();
        large_png.resize(4 * 1024 * 1024 + 1, 0);
        for (name, mime, original) in [
            ("mislabeled-png.txt", "image/png", large_png.as_slice()),
            ("mislabeled-jpeg.bin", "image/jpeg", b"\xff\xd8\xfffixture".as_slice()),
            ("mislabeled-gif.pdf", "image/gif", b"GIF89afixture"),
            ("mislabeled-webp", "image/webp", b"RIFF\x00\x00\x00\x00WEBPfixture"),
        ] {
            let attachment = deployment.file().store_issue_file(original, name, project, issue).await?;
            let result = stdio(attachments::GET, json!({"attachment_id":attachment.id}), Some(workspace)).await?;
            ensure!(result["content"][1]["type"] == "image", "{name}");
            ensure!(result["content"][1]["mimeType"] == mime, "{name}");
            ensure!(STANDARD.decode(result["content"][1]["data"].as_str().unwrap())? == original, "{name}");
        }
        let large_blob = vec![0xff; 2 * 1024 * 1024 + 1];
        for (name, mime, original) in [
            ("ascii-pdf.txt", "application/pdf", document.as_slice()),
            ("nul.txt", "application/octet-stream", b"a\x00b".as_slice()),
            ("invalid.pdf", "application/octet-stream", b"\xffb"),
            ("unknown", "application/octet-stream", b"\x80b"),
            ("arbitrary.png", "application/octet-stream", large_blob.as_slice()),
        ] {
            let attachment = deployment.file().store_issue_file(original, name, project, issue).await?;
            let result = stdio(attachments::GET, json!({"attachment_id":attachment.id}), Some(workspace)).await?;
            ensure!(result["content"][1]["type"] == "resource", "{name}");
            let resource = &result["content"][1]["resource"];
            ensure!(resource["mimeType"] == mime, "{name}");
            ensure!(resource["uri"] == format!("urn:uuid:{}", attachment.id), "{name}");
            ensure!(STANDARD.decode(resource["blob"].as_str().unwrap())? == original, "{name}");
        }

        // The C0 character takes six JSON bytes. Use the JSON-RPC ID to put the
        // same verified original exactly at the budget and then one byte over.
        let escaped = vec![1; (STDIO_RESPONSE_LIMIT - 4096) / 6];
        let attachment = deployment.file().store_issue_file(&escaped, "budget.txt", project, issue).await?;
        let args = json!({"attachment_id":attachment.id});
        let (baseline, _) = stdio_rpc(attachments::GET, args.clone(), Some(workspace), json!("x")).await?;
        let id_length = STDIO_RESPONSE_LIMIT.checked_sub(baseline).unwrap() + 1;
        let (size, result) = stdio_rpc(attachments::GET, args.clone(), Some(workspace), json!("x".repeat(id_length))).await?;
        ensure!(size == STDIO_RESPONSE_LIMIT);
        check_attachment(&result);
        ensure!(result["content"][1]["text"].as_str().unwrap().as_bytes() == escaped);
        let (_, exceeded) = stdio_rpc(attachments::GET, args.clone(), Some(workspace), json!("x".repeat(id_length + 1))).await?;
        let download = format!("{attach_url}/{}/file", attachment.id);
        ensure!(exceeded["isError"] == true);
        ensure!(exceeded["content"].as_array().unwrap().len() == 1);
        ensure!(exceeded["structuredContent"]["response_bytes"] == STDIO_RESPONSE_LIMIT + 1);
        ensure!(exceeded["structuredContent"]["limit_bytes"] == STDIO_RESPONSE_LIMIT);
        ensure!(exceeded["structuredContent"]["download_path"] == download);

        // A binary original within the storage limit can exceed the stdio wire
        // budget because of base64 expansion. The same result is sent remotely.
        let oversized_blob = vec![0xff; 13 * 1024 * 1024];
        let attachment = deployment.file().store_issue_file(&oversized_blob, "budget.bin", project, issue).await?;
        let args = json!({"attachment_id":attachment.id});
        let rejected = stdio(attachments::GET, args.clone(), Some(workspace)).await?;
        let remote_result = reqwest::Client::new().post(format!("{}/mcp", http.base))
            .header("Host", "lvk.example")
            .header("Accept", "application/json, text/event-stream")
            .bearer_auth("read-only")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":attachments::GET,"arguments":args}}))
            .send().await?.error_for_status()?.bytes().await?;
        ensure!(remote_result.len() > STDIO_RESPONSE_LIMIT);
        ensure!(rejected["isError"] == true);
        ensure!(rejected["structuredContent"]["response_bytes"] == remote_result.len());
        ensure!(rejected["structuredContent"]["download_path"] == format!("{attach_url}/{}/file", attachment.id));
        let remote_result: Value = serde_json::from_slice(&remote_result)?;
        let blob = remote_result["result"]["content"][1]["resource"]["blob"].as_str().unwrap();
        ensure!(STANDARD.decode(blob)? == oversized_blob);

        if let Some(binary) = std::env::var_os("LVK_TEST_MCP_RELAY") {
            use std::{process::Stdio, time::Duration};
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let base = format!("http://{}", listener.local_addr()?);
            let relay_app = app.clone();
            let server = tokio::spawn(async move { axum::serve(listener, relay_app).await });
            let mut relay = tokio::process::Command::new(binary)
                .env_clear()
                .env(utils::mcp_connection::BACKEND_URL_ENV, base)
                .env(utils::mcp_connection::TOKEN_FILE_ENV, data.join("access-internal.token"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()?;
            let mut input = relay.stdin.take().unwrap();
            let mut output = BufReader::new(relay.stdout.take().unwrap()).lines();
            for request in [
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                    "protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"attachment-test","version":"1"}
                }}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
                    "name":attachments::GET,"arguments":{"attachment_id":attachment.id}
                }}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
                    "name":attachments::GET,"arguments":{"attachment_id":document_id}
                }}),
            ] {
                input.write_all(&serde_json::to_vec(&request)?).await?;
                input.write_all(b"\n").await?;
                let line = tokio::time::timeout(Duration::from_secs(20), output.next_line()).await??
                    .ok_or_else(|| anyhow::anyhow!("lvk-mcp closed stdout"))?;
                let reply: Value = serde_json::from_str(&line)?;
                ensure!(reply["id"] == request["id"] && reply.get("error").is_none(), "{reply}");
                match reply["id"].as_i64() {
                    Some(1) => ensure!(reply["result"]["protocolVersion"].is_string()),
                    Some(2) => {
                        ensure!(reply["result"]["isError"] == true);
                        ensure!(reply["result"]["structuredContent"]["download_path"] == rejected["structuredContent"]["download_path"]);
                    }
                    _ => {
                        check_attachment(&reply["result"]);
                        let blob = reply["result"]["content"][1]["resource"]["blob"].as_str().unwrap();
                        ensure!(STANDARD.decode(blob)? == document);
                    }
                }
            }
            relay.kill().await?;
            server.abort();
            eprintln!("Verified transfer-limit fallback and a subsequent successful call through lvk-mcp");
        }

        // The active run stays in its own Workspace while the Issue is archived.
        sqlx::query("DELETE FROM local_workspace_links WHERE workspace_id=?").bind(workspace).execute(pool).await?;
        let archive = json!({"project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),"archive_workspaces":true});
        let saved_archive = http.value("archive_issue", archive.clone()).await;
        assert_eq!(saved_archive["status"], "succeeded", "{saved_archive}");
        assert_eq!(saved_archive["result"], json!({"issue_id":issue,"archived":true,"workspaces":[]}));
        assert_eq!(http.value("archive_issue", archive).await, saved_archive);
        let restored = stdio("unarchive_issue", json!({"project_id":project,"issue_id":issue,"request_id":Uuid::new_v4()}), None).await?;
        assert_eq!(restored["structuredContent"]["status"], "succeeded", "{restored}");
        let archived = stdio("archive_issue", json!({"project_id":project,"issue_id":issue,"request_id":Uuid::new_v4(),"archive_workspaces":true}), None).await?;
        assert_eq!(archived["structuredContent"]["result"], saved_archive["result"], "{archived}");
        ensure!(http.call("read-only", attachments::GET, target.clone()).await["isError"] == false);
        let mut archived = upload.clone();
        archived["request_id"] = json!(Uuid::new_v4());
        ensure!(http.call("runtime", attachments::UPLOAD, archived).await["isError"] == true);

        let id: Uuid = serde_json::from_value(ui_id)?;
        let file = issue_attachments::find(pool, project, issue, id).await?;
        let location = data.join("attachments").join(issue.to_string()).join(file.file_path);
        fs::write(&location, b"corrupt")?;
        let corrupt = http.call("read-only", attachments::GET, target.clone()).await;
        ensure!(corrupt["structuredContent"]["error"]["category"] == "conflict");
        fs::remove_file(location)?;
        let missing = http.call("read-only", attachments::GET, target.clone()).await;
        ensure!(missing["content"][0]["text"].as_str().unwrap().contains("missing"));
        sqlx::query("UPDATE attachments SET deleted_at=datetime('now','subsec') WHERE id=?").bind(id).execute(pool).await?;
        let deleted = http.call("read-only", attachments::GET, target).await;
        ensure!(deleted["content"][0]["text"].as_str().unwrap().contains("pending deletion"));
        let history = http.value(attachments::LIST, json!({"project_id":project,"issue_id":issue})).await;
        ensure!(history["items"][0]["deleted_at"].is_string());
        ensure!(history["items"][0]["deletion_pending"] == true);

        // Owner receipt + moved process is the existing uncertain-outcome contract.
        sqlx::query("UPDATE remote_mcp_operations SET status='running', process_instance=? WHERE request_id=?")
            .bind(Uuid::new_v4()).bind(request_id).execute(pool).await?;
        let uncertain = http.call("runtime", "get_operation", json!({"request_id":request_id,"project_id":project})).await;
        ensure!(uncertain["structuredContent"]["status"] == "uncertain");
        provider.abort();
        anyhow::Ok(())
    }.await;
    shutdown.cancel();
    result
}
